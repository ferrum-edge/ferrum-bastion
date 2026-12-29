# Adding a Ferrum product or product version

This guide is for contributors. It covers the two changes that touch the product catalog:

- a **new version** of a product Bastion already knows (the common case), which always means a
  new suite release;
- a **new product**, either deployable (a long-running service, like Edge, Foundry and Nexus) or
  not (a tool or library, like GitForgeOps, Anvil, Alloy, Migration and Contracts).

Read [CLAUDE.md](../../CLAUDE.md) first. The rules that matter most here:

- Every catalog fact cites its upstream source, and you re-verify it when you change it. Never
  invent environment variables, endpoints, ports, image names, digests or versions.
- Consume official upstream artifacts by digest or sha256. Never copy product source into this
  repository.
- Vendored upstream charts under `kubernetes/helm/vendor/` are byte-for-byte copies and are
  never edited ([ADR-0007](../adr/0007-vendored-charts-and-bridge-artifacts.md)).
- Bastion never writes gateway resources ([ADR-0005](../adr/0005-ownership-and-gitforgeops-boundary.md)).
- Bastion deploys only versions that belong to one suite release
  ([ADR-0004](../adr/0004-suite-releases-and-lockfile.md)).

## The catalog files

| File | What it holds |
|---|---|
| `catalog/products/<id>.yaml` (`kind: Product`) | one product: metadata, versions with tags, commits, images, binaries and their digests, runtime facts, upstream gaps, sources |
| `catalog/releases/<YYYY.MM.N>.yaml` (`kind: SuiteRelease`) | one suite release: one version per product, with the evidence that the versions declare each other, and the third-party images it pins (with a license) |
| `catalog/dependencies.yaml` (`kind: DependencyCatalog`) | tool minimums, and the third-party images of the suites 2026.12.0 and 2026.12.1 (closed; ADR-0012) |

The catalog is compiled into the CLI (`cli/build.rs`), so a catalog change reaches users only with
a new build.

## Adding a version of an existing product

### 1. The product entry

Add an item to `spec.versions` in `catalog/products/<id>.yaml`. Take every value from the
upstream release itself, and update the header comment with the files and tag you read. The
entry of Foundry 1.0.0 looks like this, with its digests shortened:

```yaml
- version: 1.0.0
  tag: v1.0.0
  commit: d7a294879693e0dcb3aa35fd7f8a8bd745ec0ddc      # 40 hex characters
  released: "2026-12-05"
  contracts: contracts-edge-1.0.1
  requires:
    edge: 1.0.1
    edgeImageDigest: sha256:<64 hex characters>
  images:
    - variant: default
      repositories: [docker.io/ferrumedge/ferrum-foundry, ghcr.io/ferrum-edge/ferrum-foundry]
      tag: v1.0.0
      digest: sha256:<64 hex characters>
      platforms: [linux/amd64, linux/arm64]
      user: "65532:65532"
  signature:
    type: buildkit-attestations
  migrations: {stateful: false}
```

Products that ship release binaries, CLI archives or Python packages record each asset's
`sha256` (`binaries`, `cliArchives`, `distribution`); see `catalog/products/edge.yaml`,
`catalog/products/anvil.yaml` and `catalog/products/migration.yaml`.

Resolve digests from the registry (`docker buildx imagetools inspect <repository>:<tag>`) and
checksums from the release assets. `make catalog-online` re-resolves every digest and checksum in
the catalog and fails on any difference; the `Catalog drift` workflow runs it weekly.

If the new version changes runtime facts (`spec.runtime`: ports, health endpoints, environment
variables, secrets, user), update them with their sources, and check the bundles and the CLI
(see [When the runtime changes](#when-the-runtime-changes)).

### 2. A new suite release

A stack selects exactly one suite release, and a release's members are backed by their
compatibility evidence. Put the new version in a new suite release,
`catalog/releases/<YYYY.MM.N>.yaml`, rather than changing the members of an existing one:

- `metadata.id` equals the file name and matches `YYYY.MM.N`;
- `spec.anchor` names the product and version the release is built around, and must be a member;
- `spec.products` pins one version per product;
- `spec.evidence` lists, per product, what it declares at its release tag (`edge`,
  `edgeImageDigest`, `contracts`, ...) and the `source` file you read it from;
- `spec.upgradeFrom` lists earlier suite releases a stack may move from in place. Leave it empty until
  the upgrade was rehearsed; `suite-release.py allow-upgrade` adds an entry with its record in
  `spec.upgradeEvidence` ([new suite release](new-suite-release.md), section 7);
- `spec.supportStatus` and `spec.notes`.

`scripts/verify-catalog.py` checks these things:
- every member exists in the catalog;
- each member's `requires` and `contracts` agree with the versions the release pins;
- every `edgeImageDigest` equals the default image digest of the pinned Edge version;
- every `upgradeFrom` suite is older than the release and has recorded evidence.

Stacks adopt a new suite only when someone changes `spec.suite` and runs `ferrum-bastion lock`.
Nothing upgrades automatically.

### 3. Vendored charts

When Edge's Helm charts change, re-vendor them with `scripts/vendor-upstream-charts.sh` from a
local checkout of the Edge release tag. It refuses a checkout whose commit differs from the one
recorded for that tag in `catalog/products/edge.yaml`. `scripts/verify-vendored-charts.sh` (part of `make catalog`) re-hashes every
vendored file against its `UPSTREAM.md` and fails on any change.

### 4. Nexus

Nexus publishes no image. Bastion builds it from the catalog-pinned commit
(`scripts/build-nexus-image.sh`, `ferrum-bastion build nexus`). A new Nexus version needs its
`commit` and build inputs in `catalog/products/nexus.yaml`; any build base image must be pinned by
digest (`verify-catalog.py` checks it).

## Adding a new product

### 1. Catalog entry

Create `catalog/products/<id>.yaml`:

- `apiVersion: bastion.ferrumedge.com/v1alpha1`, `kind: Product`;
- `metadata.id` equal to the file name, `metadata.name`, `metadata.repository` (must be a
  `https://github.com/ferrum-edge/` repository), `metadata.license`;
- `spec.role`, `spec.description`, `spec.deployable`, `spec.dependsOn`;
- `spec.versions` as above;
- for a deployable product, `spec.runtime` (ports, health, secrets, connection to Edge, sizing);
- `spec.upstreamGaps`: what the upstream project lacks that Bastion has to bridge;
- `spec.sources`: the upstream files every fact comes from.

Then add the product to a new suite release. `verify-catalog.py` and `scripts/gen-docs.py` have
hard-coded product lists you may need to extend: the products checked in `requires`
(`check_requires`, `check_releases`) and the column order of the compatibility matrix
(`compatibility_doc`).

### 2. A product that is not deployed

Tools and libraries are integrated, not deployed. Follow `integrations/anvil/`,
`integrations/alloy/` and `integrations/migration/`:

- the integration under `integrations/<product>/`, consuming the official release artifact by
  sha256;
- if the CLI or an integration calls the tool, its minimum version under `spec.tools` in
  `catalog/dependencies.yaml` (as `anvil` and `ferrum-migrate` are). `doctor` checks only the
  tools hard-coded in `cmd_doctor` ([`cli/src/app.rs`](../../cli/src/app.rs)) and uses a catalog
  minimum only for those: `anvil` is in that list, `ferrum-migrate` is not. For `doctor` to check
  a new tool, add it to `cmd_doctor` too;
- a test under `tests/integration/<product>/run.sh`, and a `RESULTS.md` next to it recording a
  real run. The existing scripts print their checks or write them under `.work/`; their
  `RESULTS.md` files are written by hand from that output.

### 3. A product that is deployed

A deployable product touches every layer. Expect to change:

| Area | Files |
|---|---|
| Stack schema | a property under `$defs/products` in [`schemas/ferrum-stack.v1alpha1.schema.json`](../../schemas/ferrum-stack.v1alpha1.schema.json); the object does not allow unknown products. Give every field a `description`: `make docs` writes them to [`docs/stack-file.md`](../stack-file.md) |
| Model | `Products` and the product's settings in [`cli/src/model.rs`](../../cli/src/model.rs) |
| Validation | semantic rules in [`cli/src/validate.rs`](../../cli/src/validate.rs), each with a BST code and a test in `cli/src/validate/tests.rs` |
| Secrets | the secrets the product needs, and how they reach each target type, in [`cli/src/secretplan.rs`](../../cli/src/secretplan.rs) ([ADR-0006](../adr/0006-secrets.md)) |
| Compose | a service in the Compose bundle (`containers/compose/`) and its parameters in [`cli/src/render/compose.rs`](../../cli/src/render/compose.rs) |
| Kubernetes | the upstream chart, vendored byte for byte if one exists, or a Bastion bridge chart under `kubernetes/helm/charts/` that declares itself a bridge artifact (ADR-0007); its values in [`cli/src/render/kubernetes.rs`](../../cli/src/render/kubernetes.rs) and its place in the Helm release order |
| VMs | an Ansible role or variables under `ansible/`, and [`cli/src/render/vm.rs`](../../cli/src/render/vm.rs), if the product runs on VMs |
| Plan, deploy, verify | steps in [`cli/src/plan.rs`](../../cli/src/plan.rs); health checks, status and destroy in [`cli/src/exec.rs`](../../cli/src/exec.rs) and [`cli/src/app.rs`](../../cli/src/app.rs) |
| Lockfile | product versions are locked from the suite release; check that [`cli/src/lock.rs`](../../cli/src/lock.rs) records the artifacts the new product uses |
| Profiles | `spec.products` of the profiles that include it, in `profiles/<id>/profile.yaml` |
| Starter stacks | what `ferrum-bastion init` writes |
| Render contract | the keys the CLI sets, in [`docs/architecture/render-contract.md`](../architecture/render-contract.md) |

Use only health endpoints and configuration the product documents. Where the product lacks
something Bastion needs, record it in `spec.upstreamGaps` and in
[`docs/upstream-proposals.md`](../upstream-proposals.md) rather than working around it silently.

## When the runtime changes

A change to ports, health endpoints, environment variables or secrets of a deployed product
usually reaches several places at once:

- the Compose bundle, the bridge charts and the Ansible role;
- the CLI renderers, and the golden files in `cli/tests/golden/`. Regenerate them with
  `BASTION_UPDATE_GOLDEN=1 cargo test --test golden` and review the diff;
- the render contract, in the same pull request as the interface change;
- [`cli/README.md`](../../cli/README.md) for new stack fields or flags, which must be documented in
  the same change.

## Checks before opening the pull request

```bash
make catalog        # verify-catalog.py, gen-docs.py --check, verify-vendored-charts.sh
make docs           # regenerate docs/profiles.md, docs/stack-file.md and docs/matrices/ after catalog, profile or stack schema changes
make check          # every check of CI that needs no containers, with the tools installed here
make cli-test       # cargo fmt, clippy -D warnings, cargo test, cargo deny
make catalog-online # network: re-resolve every digest and checksum
```

A new version or product of a deployed component also needs the end-to-end suites, because a
successful render or `helm template` proves nothing about a deployment:

```bash
make e2e-compose        # the Compose bundle against real containers
make e2e-cli-compose    # the CLI against real Docker Compose
make e2e-kind           # the Kubernetes bundle on a throwaway kind cluster
make e2e-cli-kind       # the CLI on a throwaway kind cluster
```

The Compose and CLI suites rewrite their `RESULTS*.md` files; the Kubernetes bundle suite writes
its evidence to `tests/e2e/kubernetes/.work/evidence/`. Results files are the evidence that
statuses rest on, so commit the ones your pull request relies on. Update `CHANGELOG.md`
(`[Unreleased]`) and `docs/STATUS.md` in the same pull request.

## Statuses and evidence

A new product or a new suite release does not raise any status by itself. Profiles and targets
keep the status their evidence supports ([ADR-0009](../adr/0009-qualification-status.md)):

- `scripts/verify-catalog.py` refuses a `partial` or `qualified` profile whose `spec.evidence`
  names no `tests/...` path, or names one that does not exist.
- A status upgrade needs a results file written by a test under `tests/` and a dated record under
  [`docs/qualification/`](../qualification/README.md), in the same pull request that changes the
  status.
- The record format is in [qualification](../architecture/qualification.md#recording-evidence).
