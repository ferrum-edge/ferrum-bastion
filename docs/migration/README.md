# Migrating to Ferrum Edge with Bastion (evaluation onboarding)

`integrations/migration/onboard.sh` takes one exported configuration file from Kong, NGINX, Traefik, Envoy or
Istio, converts it with [ferrum-migration](https://github.com/ferrum-edge/ferrum-migration) 1.6.0, validates
the result in the pinned Ferrum Edge 1.6.0 image, runs it in an isolated loopback-only evaluation
environment, tests every route, and writes a gated cutover plan and a rollback plan.

It is an **evaluation** tool. It never changes DNS, load balancers or the source platform. It never touches
production traffic. It never writes gateway resources through an admin API (ADR-0005). It stops at
ferrum-migrate's "review required" result (exit 4) unless you pass `--accept-review-required`, and even
then the cutover plan stays behind human approval gates.

Real test results: [tests/integration/migration/RESULTS.md](../../tests/integration/migration/RESULTS.md).

## Prerequisites

| Tool | Why | Notes |
|---|---|---|
| `ferrum-migrate` **1.6.0** | steps 1-3 | The script refuses other versions (catalog/products/migration.yaml, suite 2026.12.3). Install it from the release wheel after checking `SHA256SUMS` and the provenance attestation (ferrum-migration `README.md`, "Install"): `grep -F "  $wheel" SHA256SUMS \| shasum -a 256 -c - && gh attestation verify "$wheel" -R ferrum-edge/ferrum-migration && python -m pip install "$wheel"`. Set `FERRUM_MIGRATE` if it is not on `PATH`. |
| Python with PyYAML | helper `integrations/migration/lib/onboard_lib.py` | The script tries, in order, `FERRUM_MIGRATE_PYTHON`, the interpreter ferrum-migrate runs on, then `python3`. ferrum-migration depends on PyYAML, so its own interpreter normally works. |
| Docker | steps 4-6 | Pulls `docker.io/ferrumedge/ferrum-edge@sha256:ee8f41fb…` (catalog/products/edge.yaml). On Docker Desktop, `--workdir` must be in a directory Docker shares. `/private/tmp` is not shared by default, and mounts from it appear empty inside containers. |
| `openssl`, `curl` | evaluation TLS material, route probes | |
| `anvil` 1.6.0 (optional) | step 6 | Used automatically when installed. See [integrations/anvil/INSTALL.md](../../integrations/anvil/INSTALL.md). Otherwise route probes use `curl`. |
| `ferrum-bastion` (optional) | step 5 | [Install a release](../guides/installation.md) or build it from source. See "Deploy path" below. |

## Input formats (exactly what ferrum-migration 1.6.0 reads)

ferrum-migrate reads **one local regular file** (or stdin). It never follows includes. It never talks to a
gateway, a database or an admin API. The default size limit is 8 MiB (`--max-input-bytes`). Source:
ferrum-migration `README.md` "Supported sources", "Options" and "Safety model".

| `--from` | Input | Export it with |
|---|---|---|
| `kong` | DB-less `kong.yml` or a decK dump, YAML or JSON. Both share one schema; the report states which flavor it detected. | `deck gateway dump` for a database-backed Kong. The tool never reads a Kong database or Admin API. |
| `nginx` | One `nginx.conf`-syntax file with an `http {}` block, or bare `server {}` blocks. Includes are never followed. | Inline the included files first (for example `nginx -T` output trimmed to one config), and review that file. |
| `traefik` | File-provider **dynamic** configuration (`http` section), YAML, TOML or JSON. Static configuration (entryPoints) and other providers are not read. | The file-provider file(s). Every forwarding route is refused (`traefik-controls-unverified`) unless you pass `--assert-traefik-input-includes-effective-controls`. That flag is **your own statement**, made after the checklist in ferrum-migration's Options table. The tool cannot verify it. |
| `envoy` | v3 static bootstrap (`static_resources`) with HTTP connection managers and inline `route_config`. Dynamic xDS (RDS/LDS/CDS) is reported, not translated. | The bootstrap file the proxy starts with. |
| `istio` | `Gateway`, `VirtualService`, `DestinationRule` and `ServiceEntry` objects, as multi-document YAML or a `kind: List`. This is an **ingress projection**: only Gateway-bound routes become Ferrum proxies. Mesh routing, sidecars and workload mTLS are reported, not migrated. | `kubectl get gateway,virtualservice,destinationrule,serviceentry -n <ns> -o yaml`. With `--kubernetes-service-discovery`, also include the `Service` objects. |

ferrum-migration 1.5.0 and later also read Tyk Gateway definitions; `onboard.sh` does not take them.

Only HTTP(S) reverse proxying is migrated. TCP, UDP, TLS passthrough, mail, static files, dynamic xDS and
Istio subsets are reported, not translated. File mode serves one default frontend certificate.

### What the bundled upstream examples produce

These are `ferrum-migrate check --json` results on ferrum-migration v1.0.1 `tests/fixtures/` (commit
`77d5f430`), run on 2026-12-06. Exit 4 is expected: each example deliberately contains items that cannot be
translated.

| Input | Exit | Source routes | Migrated | Refused | Fail-closed 503 placeholders | Error caveats | Error codes |
|---|---|---|---|---|---|---|---|
| Kong `kong.yaml` | 4 | 4 | 3 | 1 | 1 | 3 | `kong-basicauth-credentials`, `prefix-string-siblings`, `route-refused` |
| NGINX `nginx.conf` | 0 | 5 | 5 | 0 | 0 | 0 | - |
| Traefik `dynamic.yaml` | 4 | 7 | 0 | 7 | 6 | 8 | `route-refused`, `traefik-controls-unverified` |
| Traefik `dynamic.yaml` + assert flag | 4 | 6 | 4 | 2 | 2 | 5 | `prefix-string-siblings`, `route-refused` |
| Traefik `dynamic.toml` | 4 | 1 | 0 | 1 | 1 | 2 | `route-refused`, `traefik-controls-unverified` |
| Traefik `dynamic.toml` + assert flag | 4 | 1 | 1 | 0 | 0 | 1 | `prefix-string-siblings` |
| Envoy `envoy.yaml` | 4 | 5 | 4 | 1 | 1 | 2 | `prefix-string-siblings`, `route-refused` |
| Istio `istio.yaml` | 4 | 5 | 4 | 1 | 1 | 5 | `istio-short-host`, `prefix-string-siblings`, `route-refused` |

The full onboarding (steps 1-8) was run end to end on the NGINX and Kong examples. See RESULTS.md.

## Usage

```bash
integrations/migration/onboard.sh --from nginx --input ./nginx.conf --name shop
integrations/migration/onboard.sh --from kong  --input ./kong.yaml  --name shop --accept-review-required
integrations/migration/onboard.sh --teardown --name shop
```

| Option | Meaning |
|---|---|
| `--from kong\|nginx\|traefik\|envoy\|istio`, `--input FILE`, `--name NAME` | Required. `NAME` names the evaluation: container `<name>-mig-eval-edge`, network `<name>-mig-eval-net`. |
| `--workdir DIR` | Output directory. Default `./ferrum-migration-eval/<name>`. Must be new or empty. Created with mode 0700. |
| `--replace` | Reuse a workdir this script created: removes its previous outputs and evaluation container. |
| `--organization LABEL` | `metadata.organization` in the generated `ferrum-stack.yaml`. Default `local`. |
| `--input-format F`, `--tls-only`, `--strict`, `--kubernetes-service-discovery`, `--assert-traefik-input-includes-effective-controls` | Passed to ferrum-migrate unchanged. |
| `--accept-review-required` | Continue after ferrum-migrate exit 4, for evaluation only. The summary records it. |
| `--deploy-via auto\|bastion\|container` | Step 5 path. Default `auto`. See "Deploy path" for the options that need the container path. |
| `--http-port N`, `--https-port N` | Host ports on 127.0.0.1. Defaults 18080 and 18443. |
| `--eval-network NAME` | Attach the evaluation container to an existing Docker network, such as one holding staging backends. |
| `--tls-cert F --tls-key F [--tls-ca F]` | Evaluation frontend certificate. Default: a throwaway CA and leaf, valid 7 days. |
| `--mount HOST:CONTAINER` | Extra read-only file for other paths `ferrum.conf` names. Repeatable. |
| `--secret-env-file F` | Env file with secret settings the evaluation needs. Must have no group or other permissions (`chmod 600`). Never printed. |
| `--edge-image REPO@sha256:D` | Override the catalog image (for example a mirror). Must be digest-pinned. |
| `--acceptance auto\|anvil\|curl` | Step 6 tool. Default `auto`: Anvil if installed, otherwise curl. |
| `--ready-timeout S` | How long step 5 waits for the evaluation gateway. Default 90 on the container path. On the `ferrum-bastion` path a given value becomes `--timeout`, the timeout of its external commands (exceptions: `cli/README.md`); without it the CLI's own default (600) applies. |
| `--probe-timeout S` | Timeout of each curl probe in step 6. Default 10. |
| `--teardown-after` | Remove the evaluation container and network after step 6. |

### Exit codes

| Code | Meaning |
|---|---|
| 0 | All eight steps done; acceptance passed. |
| 2 | Usage error. |
| 3 | ferrum-migrate rejected the input or failed. Its own exit code is printed. |
| 4 | Review required (ferrum-migrate exit 4). Nothing was validated or deployed. Read `02-convert/migration-report.md`. ferrum-migration 1.6.0 reports an error for many settings for which 1.5.0 gave only a warning or nothing, and 1.7.0 for settings that 1.6.0 lost without a word, such as an NGINX `include`. So an input that passed before can end here. With `--strict`, every conversion that migrates a route ends here. With `--accept-review-required` the script does not stop: it evaluates the output anyway, and cutover stays gated. |
| 5 | `ferrum-edge validate` failed (`04-validate/validate.log`). |
| 6 | Evaluation deploy failed. |
| 7 | Acceptance failed (`06-acceptance/results.tsv`). The evaluation keeps running for inspection. |
| 8 | Prerequisite missing or wrong version. |

## The eight steps and what each writes

| Step | What happens | Output in `--workdir` |
|---|---|---|
| 1 inspect | `ferrum-migrate platforms` and `check --json`. Reads the one file, writes nothing else. Records the source file's sha256. | `01-inspect/` |
| 2 report | `ferrum-migrate convert --out`. Summarises migrated, refused and fail-closed counts and every error caveat. Exit 4 stops here unless `--accept-review-required`. | `02-convert/` (`migration-report.{json,md}`, `resources.yaml`, `ferrum.conf`, `summary.txt`) |
| 3 config | Writes `ferrum.conf`, the copy the evaluation validates and runs, and `ferrum.env`, which holds every one of its settings as explicit container environment (see the next section). Lists listeners and routes. Generates evaluation TLS material when the converted config serves HTTPS: a throwaway RSA-2048 CA and leaf, 7 days, SAN `localhost`, `127.0.0.1` and the route hosts (or uses `--tls-cert`/`--tls-key`/`--tls-ca`). When the routes are HTTPS-only (`frontend_protocols: https`, also with `--tls-only`) and the source names no certificate, ferrum-migrate turns plaintext off and leaves the certificate paths commented out; the evaluation copy then adds `FERRUM_FRONTEND_TLS_CERT_PATH=/cfg/eval.crt` and `FERRUM_FRONTEND_TLS_KEY_PATH=/cfg/eval.key` so the evaluation certificate serves HTTPS. `02-convert/ferrum.conf` is not changed; cutover needs the real certificate paths. A `ferrum.conf` that sets only one of the two paths is refused (exit 3). | `03-config/` |
| 4 validate | `ferrum-edge validate --settings ferrum.conf --spec resources.yaml` in the pinned Edge image. Runs with `--network none --read-only --cap-drop ALL`, as your uid, with the evaluation certificate mounted at the paths `ferrum.conf` names. | `04-validate/validate.log` |
| 5 evaluate | Writes `ferrum-stack.yaml` (profile `migration-evaluation`, compose target, own project, `bindAddress: 127.0.0.1`). Then deploys, see "Deploy path". | `05-evaluation/` |
| 6 acceptance | Probes every route, from the source host where Host routing applies. Migrated routes must answer non-5xx. Refused placeholders must answer 503. Gateway-authored errors are flagged by `X-Gateway-Error`. With Anvil: `integrations/anvil/run-acceptance.sh` with a generated OpenAPI suite for the routes it can carry (one GET per path); refused placeholders and routes that share a path with another route (for example the same path on two hosts) are probed per route with curl. Every probed route needs its own result: a route with no result in the Anvil report fails. Anvil is not run when no route qualifies. | `06-acceptance/results.tsv` |
| 7 cutover plan | Facts table, pre-checks, approval gate A, weighted shift 1 % → 5 % → 25 % → 50 % → 100 % (each stage gated, with an observation window), abort criteria, approval gate B. | `cutover-plan.md` |
| 8 rollback | Shift weights back to the source (no approval needed to roll back), then evaluation and production teardown commands. | `rollback.md` |

`onboarding-summary.md` collects the result of every step. The source file's sha256 is checked again at the
end. A changed source fails the run.

## The Edge image environment overrides `ferrum.conf`

The official Edge image sets `FERRUM_MODE=database` and `FERRUM_LOG_LEVEL=warn` in its environment (Edge
`Dockerfile.release`). Ferrum Edge reads `ferrum.conf` only for settings the environment does not set, so with
`--settings ferrum.conf` alone the image starts in **database** mode. ferrum-migration writes `ferrum.env`
beside `ferrum.conf` for this reason.

onboard.sh writes its own `03-config/ferrum.env`, because the evaluation's `ferrum.conf` can also name an
evaluation certificate. It parses `ferrum.conf` with Edge's rules (quotes, inline ` #` comments, duplicate keys
refused) and passes every setting with `--env-file` to both validate and run. It fails closed (exit 3) on a
value it cannot pass safely as an environment value.

## Deploy path (step 5)

- **`ferrum-bastion`**: used when the CLI is on `PATH` **and** the converted settings and the options you
  give can be expressed by `ferrum-stack.yaml`. The script runs `ferrum-bastion lock && ferrum-bastion deploy --env evaluation --non-interactive`
  in `05-evaluation/`.
  - "Expressible" means that the stack has a field for every converted setting, except for the admin
    listener below. A compose target does not
    apply `products.edge.env` (BST-3096), so for example `FERRUM_TRUSTED_PROXIES` or
    `FERRUM_MAX_REQUEST_BODY_SIZE_BYTES` makes the conversion not expressible, as do reserved variables
    (cli/src/validate.rs `RESERVED_EDGE_ENV`) and secret-looking ones. Listener ports and the frontend TLS
    paths are mapped onto stack fields: the evaluation host ports become `compose.ports` (published N:N, so
    the container listens on the evaluation port rather than the source's), and the evaluation certificate
    becomes `frontendTls` `existing`. A source that disables the plaintext listener
    (`FERRUM_PROXY_HTTP_PORT=0`) is not expressible: the compose target always runs it.
  - The admin listener differs. ferrum-migration writes `FERRUM_ADMIN_BIND_ADDRESS=127.0.0.1`, which step 4
    validates and the evaluation container runs with. On the compose target the container listens on
    `0.0.0.0`, its allowlist admits loopback and the project subnet, and the host port is published on
    loopback only.
  - When the settings are not expressible, `auto` takes the container path and `--deploy-via bastion` is
    refused (exit 6). `05-evaluation/expressible.txt` names the settings, not their values. The NGINX example
    is not expressible; the Kong example is.
  - `--eval-network`, `--edge-image`, `--mount`, `--secret-env-file` and a `--ready-timeout` below 10 have no
    counterpart in the stack or the CLI. With one of them, `auto` takes the container path and
    `--deploy-via bastion` is refused (exit 2), so step 5 never leaves out something step 4 validated with.
  - The generated stack sets `products.anvil.acceptance: false`: acceptance is step 6 (`--acceptance`).
  - Tested: tests/integration/migration case J runs the Kong example through this path (lock, deploy,
    acceptance through Edge, `--teardown-after` with `ferrum-bastion destroy`).
- **Container** (otherwise): one hardened container, `<name>-mig-eval-edge`, in file mode.
  - Hardening: `--read-only`, tmpfs `/tmp`, `--cap-drop ALL`, `no-new-privileges`, pids and memory limits.
  - Ports are published on `127.0.0.1` only.
  - Labels: `com.ferrumedge.bastion.purpose=migration-evaluation`, plus stack, environment and
    `ownership=managed`.
  - Readiness is `/app/ferrum-edge health` inside the container. The admin listener stays on the container's
    loopback.

`--teardown --name N` removes only a container and network carrying the migration-evaluation label. For a
Bastion-deployed evaluation it runs `ferrum-bastion destroy --env evaluation --confirm evaluation --delete-data`
in `05-evaluation/` (the flag itself is the confirmation; the evaluation environment is never protected and
destroy acts only on managed resources).

## Safety notes

- **Probes reach real backends.** The evaluation Edge forwards one `GET` per route to the backends named in the
  source configuration, and Anvil may send more. Point it at staging or simulated backends: use
  `--eval-network`, or a host whose DNS resolves to staging. Do not evaluate against production backends you
  may not load.
- Loopback only: nothing listens beyond `127.0.0.1` on the host.
- Secrets: the script never prints `--secret-env-file` contents. ferrum-migrate withholds credentials unless
  you pass `--include-secrets`, and onboard.sh never passes it.
- Refused routes become 503 placeholders (`ferrum-migration/status: refused`) by design. The cutover plan
  makes resolving each one a pre-check.

## Hand-off to GitForgeOps (production)

In production, gateway resources belong to GitForgeOps or to you, not to Bastion (ADR-0005). ferrum-migration
writes **file-mode** resources (`resources.yaml`), not a GitForgeOps `kind/spec` tree.

GitForgeOps documents `gitforgeops import --from-file PATH --output-dir DIR` for gateway **backup** files
(GitForgeOps `README.md` "Adopting an existing gateway", `docs/reference.md` "Import details"). Case I of
`tests/integration/migration/run.sh` imports the ferrum-migration output of the bundled examples and runs
`gitforgeops validate` on the result; its RESULTS.md names the versions it ran with.

Neither upstream documents this pairing, so treat it as a reviewed, manual step, and validate the tree
imported from **your** `02-convert/resources.yaml`, not just the example:

```bash
# pinned image from catalog/products/gitforgeops.yaml; no network needed
docker run --rm --network none --read-only --tmpfs /tmp --user "$(id -u):$(id -g)" \
  -v "$PWD/handoff:/work" -w /work \
  docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:c51a91d27a6a1198c2300fd178c6e88ec80871d0661cee61de28492699e24f83 \
  import --from-file /work/resources.yaml --output-dir /work/tree
```

- Import into an **empty** scratch directory, one namespace per run.
- If import stops on a plugin value, confirm the named paths are not credentials. For example, the
  `response_transformer` `rules[].key` values in the NGINX example are header names. Then re-run with
  `--allow-plaintext-plugin-config <plugin_name>`. Never accept a real credential as plaintext. With
  ferrum-migration v1.4.0 the NGINX example also needs it for `request_termination`: its
  `headers.location` values are redirect paths.
- When anything was captured as a secret, `--credential-bundle-output PRIVATE_PATH` is required. Keep it
  outside the tree and any Git worktree. With GitForgeOps 1.4.0 and earlier the Istio example needs it too:
  they take the template `$(client_ip)` for a secret and write a placeholder instead. Seed that slot
  from the bundle before you apply.
- Copy `tree/<namespace>/` into `resources/<namespace>/` on a branch of your GitForgeOps repository. Run
  `gitforgeops validate`, then open a pull request (GitForgeOps README steps 3-5).
- `gitforgeops validate` runs Edge's own check, which reads the certificate files the resources name. They
  must exist at those paths where it runs: the Istio example names `/etc/certs/internal-ca.pem`.
- Start the namespace in `ownership.mode: shared`, and keep it shared while Ferrum Nexus uses the same
  namespace (ADR-0005). See [gitops/gitforgeops/README.md](../../gitops/gitforgeops/README.md).

Ferrum database or control-plane mode is out of scope for this script. ferrum-migration's own advice is to
validate in file mode and then import through the Admin API yourself. Bastion never does that import.
