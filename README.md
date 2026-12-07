<p align="center">
  <img src="docs/ferrum_bastion.png" alt="Ferrum Bastion" width="300" />
</p>

<h1 align="center">Ferrum Bastion</h1>

<p align="center"><em>Deploy anywhere. Orchestrate everything.</em></p>

<p align="center">
  <a href="https://github.com/ferrum-edge/ferrum-bastion/actions/workflows/ci.yml"><img src="https://github.com/ferrum-edge/ferrum-bastion/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI" /></a>
  <a href="https://github.com/ferrum-edge/ferrum-bastion/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-PolyForm%20Noncommercial-blue" alt="License" /></a>
  <img src="https://img.shields.io/badge/rust-1.89%2B-orange" alt="Rust 1.89 or later" />
</p>

Ferrum Bastion deploys the Ferrum product suite on infrastructure you already run, with tools you
already use. You describe a deployment in one file, `ferrum-stack.yaml`. The `ferrum-bastion` CLI
validates it against a catalog of pinned product releases, writes a lockfile with image digests,
renders the parameter files of the native bundles in this repository (Docker Compose, Helm,
Ansible, OpenTofu/Terraform) and runs those tools.

> Required Notice: Copyright Ferrum Edge LLC (https://github.com/ferrum-edge)

## Status

Bastion is pre-release. The CLI is version 0.1.0 and has no published release: no binaries, no
container image and no package. Build it from source (see [Installation](#installation)).

No target is `qualified`. Some targets were exercised against real Docker Compose and a real kind
cluster; no cloud provider has been applied for real. `upgrade` and `rollback` do not exist.
[`docs/STATUS.md`](docs/STATUS.md) is the implementation-status document: what exists, what was
exercised, and what was not.

## What Bastion is and is not

Bastion is:

- a command-line tool that runs on your workstation or CI runner. It installs no agent, runs no
  server and sends no telemetry ([ADR-0001](docs/adr/0001-compose-official-artifacts.md));
- a renderer. Its output is plain Compose files, Helm values, Ansible inventories and Terraform
  variables, with a `README.md` per target that shows how to apply them without Bastion;
- a consumer of official upstream artifacts. Product images, binaries and charts are pinned by
  digest or sha256 in [`catalog/`](catalog/) and in your `ferrum-stack.lock`. Vendored upstream
  charts are kept byte for byte ([ADR-0007](docs/adr/0007-vendored-charts-and-bridge-artifacts.md)).

Bastion is not:

- a gateway, developer portal, admin UI, Kubernetes replacement or hosted service;
- a gateway configuration tool. It never writes gateway resources (proxies, consumers, upstreams,
  plugin configs). Those belong to Ferrum GitForgeOps or to you
  ([ADR-0005](docs/adr/0005-ownership-and-gitforgeops-boundary.md));
- a cluster installer. On Kubernetes it installs Helm releases into a cluster and context you
  name;
- an upgrade, rollback or backup tool. Those commands do not exist (see [Commands](#commands)).

## Product suite

Bastion deploys only product versions that belong to one suite release
([ADR-0004](docs/adr/0004-suite-releases-and-lockfile.md)). The catalog holds one:
[`2026.12.0`](catalog/releases/2026.12.0.yaml), published 2026-12-06, support status `supported`.

| Product | Version | Role | Deployed by Bastion |
|---|---|---|---|
| [Ferrum Edge](https://github.com/ferrum-edge/ferrum-edge) | 1.0.1 | gateway | yes |
| [Ferrum Foundry](https://github.com/ferrum-edge/ferrum-foundry) | 1.0.0 | admin UI | yes |
| [Ferrum Nexus](https://github.com/ferrum-edge/ferrum-nexus) | 1.0.0 | developer portal | yes. Nexus publishes no image; `ferrum-bastion build nexus` builds one from the pinned commit |
| [Ferrum GitForgeOps](https://github.com/ferrum-edge/ferrum-edge-git-forge-ops) | 1.0.1 | gateway configuration through pull requests | no. Bastion validates the ownership boundary; repository bootstrap is not implemented |
| [Ferrum Anvil](https://github.com/ferrum-edge/ferrum-anvil) | 1.0.0 | API test client | no. Its CLI is used for post-deployment acceptance and optional, bounded load tests |
| [Ferrum Alloy](https://github.com/ferrum-edge/ferrum-alloy) | 1.0.0 | toolkit for API services behind Edge | no. Deployment examples and health checks only |
| [Ferrum Migration](https://github.com/ferrum-edge/ferrum-migration) | 1.0.1 | offline configuration converter | no. An onboarding script runs it ([`integrations/migration`](integrations/migration/)) |
| [Ferrum Contracts](https://github.com/ferrum-edge/ferrum-contracts) | `contracts-edge-1.0.1` | cross-product wire contracts | no. The contract versions are pinned in the lockfile |

Edge 1.0.0 was never published; 1.0.1 is the first 1.0 release. `ferrum-bastion catalog products`
and `ferrum-bastion catalog suites` print the catalog embedded in your build.

## Targets

Statuses follow [ADR-0009](docs/adr/0009-qualification-status.md): `qualified` means the full
lifecycle was exercised end to end, `partial` means some operations were exercised against real
infrastructure, `experimental` means the artifacts pass static checks but were never applied by
the project, and `planned` means nothing ships. The CLI refuses `planned` targets and warns on
`experimental` ones. The tables below are copied from the generated
[provider matrix](docs/matrices/providers.md), which also lists the evidence.

| Deployment target | Status |
|---|---|
| Docker Compose, single host (`compose`) | partial |
| Generic Kubernetes, existing cluster, Helm (`kubernetes`) | partial |
| Linux virtual machines and bare metal, Ansible and systemd (`vm`) | partial |

| Infrastructure provider | Status |
|---|---|
| Amazon Web Services (`aws`) | experimental |
| Microsoft Azure (`azure`) | experimental |
| Google Cloud (`gcp`) | experimental |
| OCI, DigitalOcean, Hetzner, Akamai, OpenShift, Rancher, K3s, RKE2, vSphere, Proxmox, OpenStack, Nomad | planned |

kind is `qualified-for-tests`: Bastion's own tests use it, and it is not a customer target. k3d
and minikube are planned.

Profiles are starting points for a stack. Their statuses are in [`docs/profiles.md`](docs/profiles.md):
`local`, `gateway`, `api-management` and `migration-evaluation` are partial; `ai-gateway`,
`enterprise`, `distributed`, `hybrid`, `air-gapped` and `custom` are experimental; `mesh` is planned.

## Quick start: Docker Compose

This deploys Edge (database mode, with an evaluation PostgreSQL) and Foundry on one workstation.
You need Docker Engine 25 or later with Compose v2 (the `docker compose` plugin 2.24 or later, or
a standalone `docker-compose`), a Rust toolchain, and free ports 8000, 8443, 9000 and 3000 on
`127.0.0.1`.

```bash
git clone https://github.com/ferrum-edge/ferrum-bastion.git
cd ferrum-bastion
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"

cp -R examples/local-compose ~/ferrum-demo
cd ~/ferrum-demo

ferrum-bastion validate
ferrum-bastion lock
ferrum-bastion plan --env dev
ferrum-bastion deploy --env dev
ferrum-bastion verify --env dev
ferrum-bastion status --env dev
ferrum-bastion destroy --env dev --confirm dev
```

- Every published port binds to `127.0.0.1`. The Edge admin API is on port 9000 and Foundry on
  port 3000.
- The gateway starts with no routes. Bastion never writes gateway resources; add them through
  Foundry, the admin API or GitForgeOps.
- Generated secrets are kept in `.bastion/secrets/demo/dev/` (files 0600). Keep `.bastion/` out
  of version control; commit `ferrum-stack.yaml` and `ferrum-stack.lock`.
- `destroy` keeps the data volumes. Add `--delete-data` to remove them too.
- This is an evaluation setup: Foundry uses static token authentication, which Bastion refuses
  in protected environments.
- On macOS, keep the stack directory under your home directory: by default Docker Desktop and
  colima do not share `/tmp` with their VM, so bind mounts from it fail.

The [Compose guide](docs/guides/getting-started-compose.md) explains each step, the state
directory, drift detection and an HTTP/3 variant.

## Installation

There is no published release. Build the CLI from source:

```bash
git clone https://github.com/ferrum-edge/ferrum-bastion.git
cd ferrum-bastion
cargo build --release --locked          # writes target/release/ferrum-bastion
```

The workspace uses the stable Rust toolchain and declares `rust-version = "1.89"`. The build
embeds `catalog/`, `profiles/`, `schemas/` and the native bundles into the binary, so rebuild after
you pull changes to any of them.

The CLI calls these tools; it never bundles them. Minimum versions come from
[`catalog/dependencies.yaml`](catalog/dependencies.yaml):

| Target | Tools |
|---|---|
| `compose` | Docker Engine 25.0, Compose v2 plugin 2.24 |
| `kubernetes` | Helm 3.14, kubectl 1.29, a Kubernetes 1.29 or later cluster |
| `vm` | ansible-core 2.17 |
| infrastructure | OpenTofu 1.8 (preferred) or Terraform 1.6 |

`ferrum-bastion doctor` checks the tools installed on your machine against these minimums.

## Commands

`ferrum-bastion --help` lists every command, and `ferrum-bastion <command> --help` its flags. The
[CLI reference](cli/README.md) describes each one.

| Command | What it does |
|---|---|
| `init` | Writes a commented starter `ferrum-stack.yaml` and `gateway/resources.yaml`. Never overwrites a file |
| `validate` | Checks the stack: JSON Schema, profile and environment merge, semantic rules |
| `lock` | Writes `ferrum-stack.lock`; `--check` exits 3 when it is missing or stale |
| `render` | Writes the parameter files of an environment to `rendered/` |
| `plan` | Prints the ordered steps a deployment would run |
| `provision` | Creates managed infrastructure with OpenTofu or Terraform, after confirmation |
| `deploy` | Deploys an environment: secrets, database, Edge, Foundry, Nexus, then verification |
| `apply` | `provision`, then `deploy` |
| `status` | Shows what is deployed |
| `verify` | Health-checks a deployed environment |
| `diff` | Compares a fresh render with what was last deployed |
| `drift` | Compares live state with the last deployment; reports only, never repairs |
| `destroy` | Removes managed resources only, after confirmation; data only with `--delete-data`. Managed infrastructure goes as a whole blueprint, so it needs `--delete-data` too |
| `doctor` | Checks local tools against the catalog minimums |
| `inventory` | Lists environments, targets and rollout waves |
| `catalog` | Shows the embedded catalog |
| `history` | Shows finished deployment runs |
| `build nexus` | Builds the Nexus image from the catalog-pinned commit |

These commands do not exist. Running one is a usage error (exit 2). Lifecycle changes go through
the stack file and lockfile instead, so that they are reviewed like any other change
([ADR-0011](docs/adr/0011-lifecycle-through-the-stack-file.md)):

| Absent | What to do instead |
|---|---|
| `upgrade` | Change `spec.suite`, run `lock`, review `diff` and `plan`, then `deploy` |
| `rollback` | Revert the commit that changed the stack and lockfile, then `deploy`. Edge in database mode and Nexus run forward-only schema migrations, so rolling back after one has run needs the database backup taken before the upgrade |
| `backup`, `restore` | Use the database service's own backups (managed-service snapshots, `pg_dump`/`pg_restore`) |
| `migrate` | Use the migration onboarding script in [`integrations/migration`](integrations/migration/) |
| `adopt` | Reference existing infrastructure with `ownership: existing`; Bastion reads it and never changes it. Bastion does not take over workloads it did not create |
| `scale` | Change the replica or instance counts in the stack, then `deploy` or `apply` |

Exit codes:

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | runtime or tool failure |
| 2 | usage or validation error |
| 3 | compatibility error (catalog, suite, lockfile missing or stale) |
| 4 | partial failure (some targets succeeded, some failed), or not verified (`verify`: a target where no check passed and at least one was skipped) |
| 5 | safety policy refused or approval required |
| 6 | missing dependency (a tool, a secret-store CLI, or a bundle not embedded in this build) |
| 130 | interrupted twice: the running tool was killed without waiting (a Kubernetes Lease may stay until it expires). A single Ctrl-C, SIGTERM or SIGHUP stops cleanly with exit 1 (BST-6005) |

With `-o json`, every command prints one JSON object to stdout.

## Documentation

Guides:

- [Getting started with Docker Compose](docs/guides/getting-started-compose.md)
- [Getting started with Kubernetes](docs/guides/getting-started-kubernetes.md)
- [VM fleets and cloud infrastructure](docs/guides/fleet-and-cloud.md)
- [Troubleshooting](docs/guides/troubleshooting.md)

Reference:

- [Implementation status](docs/STATUS.md)
- [CLI reference](cli/README.md): options, commands, diagnostics (BST codes), state directory
- [Profiles](docs/profiles.md), [provider matrix](docs/matrices/providers.md),
  [compatibility matrix](docs/matrices/compatibility.md)
- Cloud providers: [AWS](docs/providers/aws.md), [Azure](docs/providers/azure.md),
  [Google Cloud](docs/providers/gcp.md)
- [Measured results](docs/benchmarks.md) from the end-to-end test runs
- [CI templates](pipelines/README.md) and [GitOps examples](gitops/)

Design:

- [Architecture overview](docs/architecture/overview.md)
- [Render contract](docs/architecture/render-contract.md) between the CLI and the bundles
- [Qualification statuses](docs/architecture/qualification.md)
- [Architecture decision records](docs/adr/)
- [Threat model](docs/security/threat-model.md) and
  [shared responsibility](docs/security/shared-responsibility.md)

Contributing:

- [CONTRIBUTING.md](CONTRIBUTING.md) and [CLAUDE.md](CLAUDE.md)
- [Adding a provider or target](docs/guides/adding-a-provider.md)
- [Adding a Ferrum product](docs/guides/adding-a-product.md)
- [Changelog](CHANGELOG.md)

## Security

Do not report a vulnerability in a public issue. Use GitHub private vulnerability reporting on
this repository's Security tab, or email contact@ferrumedge.com with "Security" in the subject.
[`SECURITY.md`](SECURITY.md) has the details and the security model.

## License

[PolyForm Noncommercial 1.0.0](LICENSE). Commercial use requires a commercial license; see
[LICENSE-COMMERCIAL.md](LICENSE-COMMERCIAL.md).

The Ferrum products Bastion deploys carry their own licenses, and the tools it runs (OpenTofu,
Terraform, Helm, Ansible, Docker) are licensed by their projects; Bastion bundles none of them.
[`docs/licensing.md`](docs/licensing.md) covers both and the open licensing questions.
