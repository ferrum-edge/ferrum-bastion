# Implementation status

The single implementation-status document for Ferrum Bastion (ADR-0009). It says what exists, what
was exercised against real infrastructure, and what does not exist. A change that adds, removes or
re-qualifies a capability updates this file in the same commit.

Last updated: 2026-12-07 (branch `feat/bastion-foundation`, not yet released; suite release
`2026.12.0`).

Status words follow ADR-0009 ([qualification.md](architecture/qualification.md)):

- **qualified**: the full lifecycle (provision, deploy, verify, upgrade, rollback, destroy) was
  exercised end to end.
- **partial**: some operations were exercised against real infrastructure; the evidence names which.
- **experimental**: the artifacts exist and pass static checks but were never applied to real
  infrastructure by the project.
- **planned**: nothing ships.
- **unsupported**: not planned.

Nothing is **qualified**. Upgrades and rollbacks are procedures on the stack file (ADR-0011), and
the catalog holds a single suite release, so no upgrade between real releases can be exercised yet.

A successful `render`, `helm template`, `tofu validate` or `ansible-playbook --check` is not counted
as evidence of a working deployment anywhere in this document.

Every `partial` status below rests on results files under `tests/` and on the dated record
[qualification/2026-12-12-local-61.md](qualification/2026-12-12-local-61.md) (commit `cce65a3`
live Ansible systemd-container integration 51/51, full 407/407 Rust CLI tests, and static/unit/
security/lint checks, with unchanged GCP Terraform offline suite from `e5b1bf6` in
[qualification/2026-12-08-local-52.md](qualification/2026-12-08-local-52.md), unchanged live CLI
kind, CLI Compose, and migration runs from `611136f` in
[qualification/2026-12-08-local-49.md](qualification/2026-12-08-local-49.md), unchanged standalone
Kubernetes bundle run from `fe0c1df` in
[qualification/2026-12-08-local-45.md](qualification/2026-12-08-local-45.md), and unchanged
standalone Compose bundle run from `b0ebb7b` in
[qualification/2026-12-08-local-35.md](qualification/2026-12-08-local-35.md), one arm64 workstation,
no cloud).

## CLI commands

`ferrum-bastion --help` lists exactly the commands below that are not marked *absent*. Absent
commands are not advertised; running them is a usage error (exit 2).

| Command | State | Evidence and limits |
|---|---|---|
| `init` | implemented | Writes a commented starter stack and resources file per target type, then validates it. Some profile/target pairs need inputs a starter cannot supply (a database to reference, a Foundry auth mode the target can run): for those `init` still writes the files but reports `ready: false`, lists the errors with what to edit and exits as `validate` would, instead of pointing at `validate`. Unit and CLI tests (`cli/tests/cli.rs`, every non-planned profile/target pair). |
| `doctor` | implemented | Checks local tool versions against catalog minimums, including the detected Docker Compose (`docker compose` or `docker-compose`, `version --short`) against the catalog's `compose` minimum (2.24) when the stack has a Compose target or there is no stack. The tool list is fixed in code (`cmd_doctor`): a catalog minimum of a tool not in that list (for example `ferrum-migrate`) is not checked. Executor test `doctor_compares_tool_versions_with_the_catalog_minimums` (fake runner). |
| `validate` | implemented | JSON Schema, precedence merge, semantic rules (BST-xxxx codes, `cli/README.md`). Unit tests per rule. |
| `lock` (`--check`) | implemented | Writes or checks `ferrum-stack.lock`; a stale lock exits 3. Refuses a suite change outside the new suite's `upgradeFrom` (BST-2004) and a downgrade (BST-2005, checked before `upgradeFrom`) without touching the lock, and reports a newer current suite (ADR-0012). CLI tests, both e2e suites; the suite rules by unit tests and a two-suite catalog built from fake upstream releases (no real second suite exists). |
| `render` | implemented | Deterministic parameter files per target; golden tests under `cli/tests/`. The Kubernetes `deploy.sh` and companion `uninstall.sh` honor `KUBE_CONTEXT`, forward `--kubeconfig`, unset `HELM_KUBE*`, `HELM_NAMESPACE`, `HELM_DRIVER` and `HELM_DRIVER_SQL_CONNECTION_STRING` to match the CLI runner, coordinate through the namespace deployment Lease scaled to `HELM_TIMEOUT` and renewed via `resourceVersion` CAS before every mutation (`BST-5308`/`BST-5002`), create absent namespaces via `kubectl create` (re-checking labels on `AlreadyExists`), verify and establish the namespace target binding (`ConfigMap/ferrum-bastion-target`, BST-5210, including legacy ExternalSecret/Certificate detection), require `BASTION_CONFIRM=<env>` (and `BASTION_ALLOW_PROTECTED=1` for protected environments) in `uninstall.sh`, refuse foreign namespaces/releases/resources/ExternalSecrets/Certificates (and Secrets their controllers would overwrite) as the CLI does, and pass every stack value to the shell as a quoted literal (checked against stub `kubectl`/`helm`). VM renders bind `bastion_target` into `group_vars/all/bastion.yml` so `ferrum_host` records and enforces target ownership in `/etc/ferrum/bastion.json` and `.bastion-kept.json`. |
| `plan` (`-o json`) | implemented | Ordered steps, waves, ownership, `lockDigest` and `renderDigest`; portable across checkouts. CLI tests. |
| `provision` | implemented, **not exercised against a real cloud** | Runs `tofu`/`terraform` `init`, `plan -out`, `apply <plan>` after confirmation (stripping inherited `TF_CLI_ARGS*`, `TF_WORKSPACE` and `TF_DATA_DIR`), and before the apply refuses a state another stack, environment or target owns (the saved plan's `tofu show -json`; BST-5204/5205). Renders only `infrastructure/` (preserving any deployed application render such as a VM target's `inventory.yml`) and records only the `infrastructure` identity part (`infraOnly` when no application was deployed and no application render exists; legacy deployed application renders and previously miswritten `infraOnly` records coexisting with an application render keep/repair their application identity and Kubernetes inventory), skipping targets without managed infrastructure. The planning phase keeps the run `running` on disk rather than persisting `succeeded` before apply. Tested only with a fake runner. See [Real-cloud qualification](#real-cloud-qualification). |
| `deploy` | implemented | Writes each target's deployment record before its first step (what the run may create there, its cluster included, marked `pendingRun`; application identity only when no infrastructure was provisioned, preserving `appNeverDeployed` after `provision` until an application deploy succeeds and durably persisting any legacy `identity.infrastructure` and Kubernetes inventory before `render_deployed` replaces files) and again once the target's steps succeeded, updating only the application files in `deployed/` and preserving any provisioned `infrastructure/`. Binds Kubernetes namespaces to one target via `ConfigMap/ferrum-bastion-target` under the Lease (re-reading `.data.target` after create, persisting non-secret `nexusEsoFingerprint` and `nexusEsoRef` for fresh CI runners, and refusing mismatched targets or unbound legacy namespaces without prior application state, BST-5210), binds Compose projects via `com.ferrumedge.bastion.target` and `DeploymentRecord.composeDaemonId` (BST-5307), and binds VM hosts via `bastion_target` in `/etc/ferrum/bastion.json` and `.bastion-kept.json`. Recovers and cross-checks existing generated credentials from owned cluster Secrets before writing mixed-source or dependent Kubernetes Secrets (`BST-6113` on unreadable, divergent, or missing previously deployed Secrets or keys tracked via `secretKeys`, `bastion.ferrumedge.com/managed-keys`, and cluster-side prior-use checks — durable `ferrum-nexus-key-marker` ConfigMap, `ferrum-nexus-db`, and surviving `ferrum-nexus` / `ferrum-postgres` Helm releases or PVCs on fresh runners; genuinely newly added generated keys are reconciled without rotating existing keys). Re-checks deployment identity under the deployment lock. Refuses a target whose record (its last successful deployment, or an attempt that did not succeed: fail-closed, also when that attempt created nothing) is under other names than the stack gives, or (Kubernetes) whose kube context now reaches another cluster than the recorded one, by the uid of its kube-system namespace (BST-5207), two Kubernetes targets of the environment that reach the same namespace of the same cluster (or whose cluster identity cannot be proven distinct when `kube-system` is unreadable: BST-5210), and an Ansible deploy whose inventory fails to emit `BASTION_PLAYBOOK_COMPLETE` (with matching recorded `vmHostIds`) and a clean `PLAY RECAP` (BST-6015; strips `ANSIBLE_RUN_TAGS`/`SKIP_TAGS`/`LIMIT`/`CHECK`, resolves external inventories via `ansible-inventory --list` into `vmHosts`, runs read-only `identify.yml` to verify and durably persist `vmHostIds` before `site.yml` runs with `--limit`, `bastion_allowed_hosts`, and `bastion_expected_host_ids`, and supports `--retire-vm-host <host>` with BST-5014 active-host refusal and `--accept-vm-host-id <host>` for in-place VM replacement). CLI tests. Compose: real (tests/e2e/cli/compose.sh). Kubernetes: real on kind (tests/e2e/cli/kind.sh). VM (Ansible): fake runner only through the CLI; the role itself is converge-tested (tests/integration/ansible). |
| `apply` | implemented | `provision` + `deploy` + `verify`. Same evidence as its parts. |
| `status` | implemented | Compose and Kubernetes, real (compose.sh and kind.sh scenario 1; kind.sh checks that every Helm release is listed as deployed). |
| `verify` | implemented | Health checks per product; skipped checks are reported as `skipped`, never as passed. Real on Compose and kind. VM targets running `playbooks/verify.yml` require `BASTION_PLAYBOOK_COMPLETE` and a clean `PLAY RECAP` covering every recorded VM host (`vmHosts`). Blueprint-installed VM fleets: every `gateway_endpoints` entry is probed from the operator machine (HTTP(S) request, or TCP connect; UDP not probed; unreachable behind an internal load balancer is `skipped`), tested only with a fake runner. A target where no check passed and at least one was skipped is reported as not verified (`skipped`, exit 4), never as passed. |
| `diff` | implemented | Fresh render against the last deployed render. Executor test `diff_compares_a_fresh_render_with_the_last_deployment` (fake runner). |
| `drift` | implemented | Compose: live container drift, real (compose.sh scenario 3). Kubernetes: Helm release state and the live Deployments/StatefulSets (missing, replicas, images) against the rendered manifest, real on kind (kind.sh scenario 4: a Foundry scaled to 0 by hand is reported). `--fail-on-drift` also fails when something could not be checked. Report only; never repairs. |
| `destroy` | implemented | Managed resources only; confirmation required; checks deployment identity (comparing recorded parts, backfilled from any preserved application render when an `infraOnly` record coexists with one) before prompting and re-checks both identity and deployment evidence after acquiring the deployment lock; refused when the stack no longer names what a target may run (the `identity` in its deployment record, which each deployment writes before its first step, so a failed first deployment is covered, BST-5206; a target destroyed without a failed action loses its deployed render, so a targeted destroy does not block a later one, and its record with `--delete-data`; without it the record stays and describes the data kept, incorporating legacy deployed-render releases and Secrets and storing any newly readable cluster uid even when the render was reconstructed, so a later `--delete-data` still finds the claims of a release the stack dropped, and a deployment under other names is refused, BST-5207; a Kubernetes target whose kube context now reaches another cluster than its record names, or one that cannot be identified, is `failed` with nothing removed), refuses two Kubernetes targets reaching the same namespace of the same cluster before any removal (BST-5210: two selected targets are refused when both uids read equal and allowed when uids are unreadable since both are being destroyed; an unselected same-namespace sibling in `destroy --target` is cleared as distinct only by its deployment-time recorded `clusterUid` and fails closed when unbound or when the selected uid cannot be read), and fails rather than reporting success when nothing was deployed from the state directory (BST-7002), except for managed infrastructure in a remote state backend, which a fresh state directory can destroy behind the destroy plan's owner check; `--allow-protected` for protected environments; `--delete-data` for volumes/PVCs/a Bastion-created namespace (only while the stack has `kubernetes.createNamespace`; kept when it still holds objects Bastion does not own; the final listing makes one API request per resource type, so an object another writer creates from its start to the delete goes with it: see the threat model's residual risks). Compose: `docker compose down` of the whole `<stack>_<env>` project (or `compose.projectName`), only when every container, network and volume of it carries this stack environment's ownership labels (BST-5307; deploy checks the same before `up`); networks and volumes are matched by project label and by the exact names the rendered Compose files resolve to, whatever project label they carry (Compose loads only those files: no `COMPOSE_*` variable of the caller's environment reaches it). Kubernetes: takes the deployment Lease first; looks for the releases, Secrets and objects the stack names, those in any preserved legacy deployed render, and those its deployments may have installed (recorded before each deployment's first step, failed attempts included, so a release or Secret the stack dropped is removed too); removes nothing of the target while a release of its names exists without the ownership labels (`failed`, BST-5302); removes the ExternalSecrets and cert-manager Certificates it applied, and the Secrets their controllers wrote for them, before its other Secrets (a Certificate's Secret gets the ownership labels before the Certificate goes, so a retried destroy still removes it; an ExternalSecret or Certificate whose Secret cannot be read stays, `failed`) (fake runner only: no recorded run with those controllers); data-keeping `destroy` (without `--delete-data`) backfills `ferrum-nexus-key-marker` on legacy pre-marker clusters (checking `ferrum-nexus`, `ferrum-nexus-credentials`, and `ferrum-nexus-db`) before uninstalling `ferrum-nexus` and preserves `ferrum-nexus-credentials` (with `ferrum-nexus-key-marker` carrying a non-secret SHA-256 key fingerprint) and `ferrum-postgres-credentials` (plus owned managed-DB URL fallback Secrets `ferrum-edge-db`/`ferrum-nexus-db` when `ferrum-postgres-credentials` is absent or lacks a non-empty `postgres-password` key) alongside their kept data, and `destroy --delete-data` checks for surviving `ferrum-nexus`/`ferrum-postgres` PVCs independent of ownership labels and preserves those Secrets, the marker, and the namespace when PVC deletion fails, an unowned/restored PVC survives, or Nexus used a referenced external database (tracked in `DeploymentRecord.kubernetes.nexusStorage` across dropped Nexus, and kept namespace-only so it does not block managed database blueprint teardown with BST-5309). VM: `destroy` refreshes any preserved legacy `playbooks/` and `roles/` from the embedded bundle while preserving `inventory.yml`, `group_vars/`, `host_vars/`, and `bastion.env`, pins `remove.yml` to the target's authorized host set via `--limit` and `bastion_allowed_hosts`, and rejects unexpected completion markers; `playbooks/remove.yml` requires at least one Ferrum host, asserts `bastion_allowed_hosts` and `bastion_expected_host_ids` before mutating hosts, verifies that the current inventory covers every Ferrum product role recorded in `bastion.json`, and emits `BASTION_PLAYBOOK_COMPLETE` with `host_id`, and the CLI verifies completion and recorded `vmHostIds` across every recorded VM host (`vmHosts`, minus any `--retire-vm-host` and honoring `--accept-vm-host-id` while retaining the observed replacement `host_id` on data-keeping `destroy`, BST-6015 on incomplete removal, cleared inline `vm.hosts` on a previously deployed target, unexpected hosts, or changed machine identity, skipping managed-infrastructure teardown; retiring dead inline hosts pins `remove.yml` to surviving hosts with `--limit`, and retiring every recorded host is authoritative — persisted via `vmHostsRetired: true` across subsequent `provision` runs and follow-up destroys and refusing any unrecorded sibling hosts in an external inventory with BST-6015 — and skips `remove.yml` cleanly only when no active hosts remain while keeping `vmHosts` intact until teardown succeeds so retries work). Managed infrastructure goes as a whole blueprint (`tofu plan -destroy` + `apply` with inherited `TF_CLI_ARGS*`/`TF_WORKSPACE`/`TF_DATA_DIR` stripped, any database and disks included, checking local state existence against the effective `backend.tf` or initialized `.terraform/terraform.tfstate` in the working directory), so it needs `--delete-data` (BST-5203 without it); a target whose record is `infraOnly` (with no preserved application render) skips application teardown; a destroy plan that deletes nothing after a provision no destroy undid is `failed` (BST-6302), a post-apply `tofu state list` that still lists managed resources or fails is `failed` and preserves local state and the record (BST-6303; a succeeded `tofu apply` is immediately journaled as `<target>/infra-destroy-apply` bound to the target's provider, blueprint, SHA-256 of the actual rendered `backend.tf` or local state path, and workspace before `tofu state list` runs, so retrying against the same backend after a transient state-read error or interruption verifies empty state directly instead of tripping BST-6302), a target whose application teardown failed keeps its infrastructure (`skipped`), and so does one whose teardown left an application object in place although it is still there (a release or object of Bastion's names without the ownership labels, or with unreadable ownership: `failed`, BST-5309); fake runner only. Real on Compose and kind. |
| `inventory`, `catalog`, `history` | implemented | Read-only. `catalog suites` marks the current suite (the newest stable, supported one, which `init` uses) and, in JSON, each suite's `upgradeFrom`. CLI tests. |
| `build nexus` | implemented | Builds the Nexus image from an upstream commit (Nexus publishes no image). CLI tests only; the image used by the e2e suites was built with `scripts/build-nexus-image.sh`. |
| `scale` | **absent** (ADR-0011) | Change replica or instance counts in the stack, then `deploy`/`apply`. |
| `upgrade` | **absent** (ADR-0011) | Change `spec.suite`, run `lock`, review `diff`/`plan`, `deploy`. Never automatic. |
| `rollback` | **absent** (ADR-0011) | Revert the stack and lock commit, then `deploy`. Forward-only schema migrations need the pre-upgrade database backup. |
| `backup`, `restore` | **absent** (ADR-0011) | Use the database service's own backups and Edge's `GET /backup`. `validate` refuses `spec.backup.enabled: true`. |
| `migrate` | **absent** as a CLI command (ADR-0011) | The migration onboarding script covers it ([Products](#products)). |
| `adopt` | **absent** (ADR-0011) | Brownfield infrastructure is referenced with `ownership: existing` and never modified ([Cross-cutting](#cross-cutting-capabilities)). |

Global behaviour: `--non-interactive` (implied by `CI=true` or no TTY), `-o json` (one JSON object per
command), exit codes 0–6 (and 130 after a second interrupt), per-command timeouts, bounded target
concurrency (`--max-parallel`), deployment history and resumable runs (`--resume <run-id>`, bound
to the run's lock, render digest, command and targets, and refused for a run that succeeded or that
another run, finished or cut off, followed, keeping a recovered lock intact on refusal), and
redaction of secret values in all captured tool
output.

## Targets and infrastructure providers

From `catalog/providers.yaml` (the CLI refuses `planned` and `unsupported` with exit 3 and warns on
`experimental`).

| Target / provider | Status | Exercised | Not exercised |
|---|---|---|---|
| Docker Compose (single host) | partial | Bundle: tests/e2e/compose. CLI: tests/e2e/cli/compose.sh (deploy, verify, idempotency, drift, leak scan, HTTP/3, destroy, resume after a port collision). | Nexus through the CLI; the production overlay. |
| Generic Kubernetes (Helm) | partial | Bundle on kind: tests/e2e/kubernetes. CLI on kind: tests/e2e/cli/kind.sh. The shipped `examples/kubernetes-evaluation` on kind: tests/e2e/cli/kind-example.sh (one local run, 2026-12-25). | Managed clusters (EKS, AKS, GKE), cert-manager, Ingress controllers, ExternalSecrets against real providers. |
| Linux VMs / bare metal (Ansible, systemd) | partial | Role converge, drift and remove into a systemd container (tests/integration/ansible); `upgrade.yml` ran at the same version only (health-gated, `changed=0`, a no-op). A host without an ownership record that already holds Ferrum files (any product role's configured paths) or a running or installed Ferrum unit is refused unless `bastion_adopt_host=true` (tested on the controller against fixture directories and fixture unit states; the in-container steps were added after the last recorded run). | The CLI VM path against real hosts (fake runner only); the container install method; an upgrade between two versions. |
| AWS | experimental | `tofu validate`, mocked `tofu test`, checkov, trivy. | Any real apply. |
| Azure | experimental | Same as AWS. | Any real apply. |
| Google Cloud | experimental | Same as AWS. | Any real apply. |
| kind | qualified-for-tests | Used by Bastion's own tests only. | Not a customer target. |
| OCI, DigitalOcean, Hetzner, Akamai, OpenShift, Rancher, K3s, RKE2, vSphere, Proxmox, OpenStack, Nomad, k3d, minikube | planned | — | — |

## Profiles

Generated from `profiles/*/profile.yaml`; see [profiles.md](profiles.md) for evidence per profile.

| Profile | Status |
|---|---|
| local, gateway, api-management, migration-evaluation | partial |
| ai-gateway, enterprise, distributed, hybrid, custom, air-gapped | experimental |
| mesh | planned |

## Products

| Product | What Bastion does | Exercised |
|---|---|---|
| Ferrum Edge 1.0.1 | File and database mode; frontend and admin TLS (generated or existing); cp-dp gRPC TLS where Kubernetes data planes mount a CA-only Secret (generated, or `grpcTls.caKubernetesSecret`; BST-3077/3078); VM control planes: plaintext CP/DP gRPC only (non-protected environments; `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT` set by the CLI), gRPC TLS not available (BST-3088); Kubernetes and Ansible-managed VM data planes use their own admin key (`edgeDpAdminJwt`); Kubernetes data planes keep their admin API on loopback and reach the control plane on gRPC (50051) only, so `observability.prometheus.serviceMonitor` covers the control plane only (BST-4106); HTTP/3 with N:N port publishing and Alt-Svc on the public port; secrets by reference; admin API restrictions `admin.readOnly` and `admin.jwtAudience` on Kubernetes, Compose and Ansible-managed VM targets, `admin.allowedCidrs` on Kubernetes and Ansible-managed VM targets (refused on Compose, BST-3110); blueprint-installed VM fleets take Edge settings from blueprint variables instead. | Compose and kind (CLI and bundle): HTTPS with `Alt-Svc: h3`, and a QUIC version-negotiation probe answered by Edge inside the Docker network or cluster. A full HTTP/3 request from the host was skipped on the test machine (its Docker VM does not forward UDP). Admin restrictions: Compose read-only mode and audience checked live in the bundle e2e (`tests/e2e/compose/run.sh` scenario 2); VM by render tests only. |
| Ferrum Foundry 1.0.0 | Deployed behind Edge's admin API; static auth is refused with more than one replica (BST-3099). On Kubernetes, `foundry.oidc` renders oauth2-proxy with a fixed `role` (default `viewer`) or a `roleClaim`, and the Edge namespace or a `namespacesClaim` (BST-3086/3087, BST-6112 check what oauth2-proxy and the bridge chart need). | Compose and kind. OIDC: the rendered values pass the bridge chart (`helm template` of the golden values in tests/e2e/kubernetes/static.sh), and tests/integration/foundry-oidc signs in through the rendered oauth2-proxy configuration (pinned image) against a test OIDC provider and checks the identity headers, and, for the chart and the Compose production overlay's nginx + oauth2-proxy, that a session is refreshed and ends once the provider disables the user; no sign-in against a real identity provider was run. |
| Ferrum Nexus 1.0.0 | Built locally from an upstream commit (`build nexus`); requires Edge public-only backends unless `allowPrivateUpstreams` (BST-3009), checked on every target type; Compose renders both settings into `bastion.env` and defaults `allowPrivateUpstreams` to true when unset. | Bundle on Compose and kind; not through the CLI on Compose. |
| GitForgeOps 1.0.1 | Ownership boundary (ADR-0005): validated `ownershipMode`, documented pipeline split. Bastion never writes gateway resources. Repository bootstrap is a standalone script, not a CLI command: [`gitops/gitforgeops/bootstrap.sh`](../gitops/gitforgeops/README.md) prints the plan by default; with `--execute --i-understand-this-modifies-github` it creates the repository, applies the settings baseline, sets `FERRUM_GATEWAY_URL` and opens the configuration pull request. | Validation tests. The bootstrap script's dry run, its generated configuration (validated by the pinned GitForgeOps image) and its refusals ([gitops/gitforgeops/tests](../gitops/gitforgeops/tests/RESULTS.md), 72 checks, including `--execute` step-failure handling with stubbed `gh`/`git`/`python3`). **The `--execute` path has never been run against GitHub**: no repository was created and no GitHub setting was changed. |
| Anvil 1.0.0 | Post-deploy acceptance probe; load tests only with `products.anvil.load.enabled` **and** `--allow-load-test`, bounded by virtual users, duration and request rate. Acceptance runs against Compose and VM targets; on Kubernetes it is reported `skipped`. | tests/integration/anvil (the acceptance script `verify` runs). No e2e test runs acceptance through `verify`. |
| Alloy 1.0.0 | Deployment examples and health checks. | tests/integration/alloy. |
| Migration 1.0.1 | 8-step onboarding (`integrations/migration/onboard.sh`); evaluation through a hardened container or `ferrum-bastion`; never cuts traffic over. | tests/integration/migration (41 checks without Anvil, plus 9 for HTTPS-only routes without a source certificate, case Q; including the `ferrum-bastion` path, case J). |
| Contracts | Catalog entry and contract versions pinned in the lockfile. | Catalog verification. |

## Infrastructure as code and pipelines

| Area | Status |
|---|---|
| Terraform/OpenTofu modules and blueprints (`terraform/`) | experimental: validated offline only. |
| VM fleets installed by a blueprint (`aws-vm-fleet`, `azure-vmss-fleet`, `gcp-mig-fleet`) | experimental: the CLI passes `products.edge.mode` and the `configFile` document to the blueprint and probes its `gateway_endpoints` in `verify`; tested with mocked `tofu test` and a fake runner only. No Ansible run and no delivery of `spec.secrets` to the instances (BST-3073); Edge credentials reach the instances as cloud secret references ([secrets](security/secrets.md)). |
| Single-instance cloud-native templates (`cloud-native/`) | experimental: rendered and linted only. |
| Ansible role `ferrum_host` | partial: converge-tested in a systemd container. |
| Ansible role `ferrum_foundry` | partial: role logic is unit-tested, and the pinned image is started with the role's account and container restrictions (`tests/integration/ansible`); no Foundry converge on a host. |
| Helm charts (Foundry, Nexus, bastion-postgres) and the vendored upstream charts | partial: installed on kind. |
| Kustomize base and overlays | experimental: built and schema-checked only. |
| Argo CD and Flux examples (`gitops/`) | experimental: schema-checked, and the Argo CD destinations are checked to be one per environment; no sync was run. |
| CI templates (`pipelines/`: GitHub Actions, GitLab CI, Azure DevOps, Jenkins) | experimental: linted; never run on the real CI platforms. |
| Observability examples (`integrations/observability/`) | partial: validated with the tools' own config checkers, plus a one-off live Prometheus scrape of Edge; see its README. |

## Cross-cutting capabilities

| Capability | State |
|---|---|
| Stack schema `bastion.ferrumedge.com/v1alpha1`, profiles, environment overrides (except `products.nexus.image`, which is stack-wide: BST-3026) | implemented |
| Lockfile with digests, contract versions and a stack digest | implemented; the catalog digest covers only the selected suite's facts, so adding suites leaves other locks valid (ADR-0012). |
| Several suite releases, upgrade paths (`upgradeFrom`) and the current suite | implemented (ADR-0012); exercised with a two-suite catalog built from fake upstream releases only. The catalog holds one real suite. |
| Adopting upstream releases (`scripts/suite-release.py`, `scripts/pin-sites.yaml`) | implemented: resolves catalog entries from published releases, writes candidate suites, moves every pin outside `catalog/` (`make catalog` fails on a pin left behind). Unit tests against a fake upstream (`tests/unit/test_suite_release.py`); against the real upstream it re-derives every pinned version of suite 2026.12.0 identically. No new upstream release has been adopted with it yet. |
| Secrets by reference (generate, env, file, kubernetes, externalSecret, aws, azure, gcp, vault, sops) | implemented; generated values live in a 0700 store under `.bastion/` (files 0600) and never reach rendered files, plans, history or output (leak scans in both CLI e2e suites). |
| Protected environments | implemented: `--confirm <env>` for deploy, `--allow-protected` for destroy, no `--update-lock`. |
| Deployment lock (Compose: state directory; Kubernetes: a Lease, never one without this stack environment's ownership labels, BST-5308) | implemented |
| Fleet orchestration (waves, `rollout.maxParallel`, partial-failure exit 4) | implemented; exercised with one target per environment only. |
| Brownfield | `ownership: existing` infrastructure is read, never changed or destroyed. There is no `adopt` command. |
| Observability | configuration examples only; Bastion ships no agent or telemetry. |
| Licensing | documented ([licensing.md](licensing.md)); no product implements license keys, so Bastion has none. |
| Windows orchestration hosts | not tested (Linux and macOS only). |
| Release programs and bundles archive (Linux glibc 2.28+, macOS 15+; signed checksums, provenance, SBOMs) | workflows exist, **never run**: no rehearsal and no tag. The packaging, the download commands and the draft handling have offline tests (`make test-release`). |
| Public compatibility contract ([support-policy.md](support-policy.md), ADR-0013) | documented; commands, flags, exit codes, the stack schema and the lock rule are held by `cli/tests/contract.rs`. |

## Real-cloud qualification

Real-cloud runs create billable resources and never run automatically. The procedure and the
manually dispatched workflow are described in [qualification/README.md](qualification/README.md).
No real-cloud run has been recorded.

## Test evidence

| Suite | Command | Results |
|---|---|---|
| CLI unit, golden and integration tests | `make cli-test` | CI |
| Catalog verification | `scripts/verify-catalog.py` | CI |
| Release packaging, installation commands, Kubernetes documentation | `make test-release` | CI |
| Compose bundle | `make e2e-compose` | [tests/e2e/compose/RESULTS.md](../tests/e2e/compose/RESULTS.md) |
| Kubernetes bundle on kind | `make e2e-kind` | [tests/e2e/kubernetes/RESULTS.md](../tests/e2e/kubernetes/RESULTS.md) |
| CLI on Compose | `make e2e-cli-compose` | [tests/e2e/cli/RESULTS.md](../tests/e2e/cli/RESULTS.md) |
| CLI on kind | `make e2e-cli-kind` | [tests/e2e/cli/RESULTS-kind.md](../tests/e2e/cli/RESULTS-kind.md) |
| Shipped Kubernetes example on kind | `make e2e-cli-kind-example` | [tests/e2e/cli/RESULTS-kind-example.md](../tests/e2e/cli/RESULTS-kind-example.md) |
| Ansible role | `make test-ansible` | [tests/integration/ansible/README.md](../tests/integration/ansible/README.md) |
| Anvil, Alloy, Migration integrations | `tests/integration/*/run.sh` | `tests/integration/*/RESULTS.md` |
| Terraform (offline) | `tests/terraform/` | CI |
