# Adding a provider or a deployment target

This guide is for contributors. It lists the files that change when you add an infrastructure
provider (a cloud or platform that Bastion provisions with OpenTofu/Terraform) or a new deployment
target type (a way of running the products, like `compose`, `kubernetes` and `vm`), and the
checks and evidence a pull request needs.

Read [CLAUDE.md](../../CLAUDE.md) first. The rules that matter most here:

- Bastion has no cross-cloud abstraction. Each provider gets small modules in its own vocabulary
  ([render contract](../architecture/render-contract.md), section 5;
  [ADR-0008](../adr/0008-terraform-blueprints.md)).
- Rendered output must stay usable without Bastion
  ([ADR-0001](../adr/0001-compose-official-artifacts.md)).
- A new provider or target starts as `planned` or `experimental`. A higher status needs recorded
  evidence ([ADR-0009](../adr/0009-qualification-status.md), [qualification](../architecture/qualification.md)).
  A successful `render`, `tofu validate` or `helm template` is not evidence.
- Never invent provider APIs, variables, endpoints or image names. Cite the provider
  documentation you used in the module README.

## Where providers and targets are declared

[`catalog/providers.yaml`](../../catalog/providers.yaml) holds three lists:

| List | Entries | Meaning |
|---|---|---|
| `targets` | `compose`, `kubernetes`, `vm` | how products run; the `type` of a stack target |
| `infrastructure` | `aws`, `azure`, `gcp`, and the planned entries | what `provision` can create with OpenTofu/Terraform |
| `localClusters` | `kind`, `k3d`, `minikube` | clusters for Bastion's own tests |

Each entry has an `id`, a `name`, a `tier`, a `status` and, where it applies, `tools`,
`blueprints` and `evidence`. The CLI reads the status: `planned` and `unsupported` are refused
(BST-2013 for target types, BST-2015 for providers, exit 3) and `experimental` prints a warning
(BST-2014). [`docs/matrices/providers.md`](../matrices/providers.md) is generated from this file.

The planned entries (OCI, DigitalOcean, Hetzner, Akamai, OpenShift, Rancher, K3s, RKE2, vSphere,
Proxmox, OpenStack, Nomad, k3d, minikube) have no design in the repository yet. Decide in your
pull request whether the work is an infrastructure provider, a new target type, or evidence for an
existing target.

## Adding an infrastructure provider

### 1. Modules and blueprints

```text
terraform/
  modules/<provider>/<module>/       small composable modules (main.tf, variables.tf, outputs.tf, README.md)
  blueprints/<provider>-<name>/      runnable root configurations that call the modules
```

Follow the existing providers (`terraform/modules/aws/`, `terraform/blueprints/aws-vm-fleet/`):

- Blueprints call modules through relative paths (`../../modules/<provider>/...`). `render` copies
  the tree with the same layout, so keep the paths relative.
- Every blueprint accepts the common variables of render contract section 5: `stack_name`,
  `environment`, `target_name`, `region`, `labels`, `ferrum_edge_image`, `ferrum_edge_version`,
  `ferrum_edge_binary_sha256`, `enable_http3`. It may ignore the ones that do not apply. The
  stack's `infrastructure.variables` may not set them (BST-3093).
- Every resource a blueprint creates that supports labels or tags carries
  `managed-by = ferrum-bastion`, `bastion-stack`, `bastion-environment` and `bastion-target` (from
  `target_name`), and the caller cannot override them. Destroy requires all four on the state it
  removes. Give every resource a name with the blueprint's prefix: some take no labels (on Google
  Cloud, for example Cloud NAT and firewall rules) and are found only by name.
- Blueprints emit the outputs every existing blueprint has: `gateway_endpoints` (a list of
  `{name, address, port, protocol}`), `database_url_secret_ref` (a provider-native reference,
  never the value) and `ansible_inventory` (group to host list, for VM fleets). The CLI uses only
  `gateway_endpoints` (`verify` probes every entry); the other two are for the operator.
- Look up what the customer already has (networks, databases, DNS zones) by ID instead of
  creating it. Never create the state backend; `backend.tf` only points at the one the stack
  declares.
- Follow the security rules in [`terraform/README.md`](../../terraform/README.md).

A VM fleet blueprint that installs Edge itself (cloud-init, no Ansible) is a *blueprint-installed*
fleet. Add its Edge mode variable to `EDGE_MODE_VARIABLES` in
[`cli/src/render/infra.rs`](../../cli/src/render/infra.rs); the unit test
`edge_variables_exist_in_the_blueprints` checks that the variable exists in the blueprint.

### 2. Catalog and schema

- Add or update the entry in `catalog/providers.yaml`: `status: experimental` (never higher
  without evidence), `tools: [tofu-or-terraform]`, and `blueprints: [...]`.
  `scripts/verify-catalog.py` fails when a listed blueprint has no `terraform/blueprints/<name>/`
  directory. A stack whose blueprint is not listed for its provider is refused (BST-2016).
- Add the provider id to the `infrastructure.provider` enum in
  [`schemas/ferrum-stack.v1alpha1.schema.json`](../../schemas/ferrum-stack.v1alpha1.schema.json).
  It lists `aws`, `azure` and `gcp` today.
- If stacks should read secrets from the provider's secret store, that is a separate change to
  the secret references (`cli/src/model.rs`, `cli/src/secrets.rs`, the schema, and the
  secret-store CLIs that `doctor` checks in `cli/src/app.rs`).

### 3. Tests

- Add `tests/terraform/<provider>/` with a `run.sh` and mocked `tofu test` files, like
  `tests/terraform/aws/`. Add the script to the `test-terraform` target in the
  [`Makefile`](../../Makefile). The existing scripts run `tofu fmt`, `tofu validate`, mocked
  `tofu test`, checkov and trivy.
- `make lint` checks OpenTofu code only under `terraform/`: `tofu fmt -check` on the tree, and
  `tofu validate` on every directory there with `.tf` files tracked by git (`git add` new ones
  first).
- Add an example stack under `examples/` only if it is meant to be used. If you do, copy its
  `ferrum-stack.yaml` byte for byte to `cli/tests/fixtures/<name>/`, add `<name>` to the
  hard-coded list in the test `fixtures_match_examples` (`cli/tests/cli.rs`), which compares only
  the examples it names, and add golden files under `cli/tests/golden/`
  (`BASTION_UPDATE_GOLDEN=1 cargo test --test golden`).
- Write a manual, opt-in procedure for a first real run, like
  [`tests/terraform/aws/REAL_CLOUD.md`](../../tests/terraform/aws/REAL_CLOUD.md): an isolated
  account, budget alerts, a time-to-live, and a verified teardown. Real-cloud runs never start
  automatically.

### 4. Documentation

- `docs/providers/<provider>.md`, like [`docs/providers/aws.md`](../providers/aws.md): what the
  blueprints create, the variables, cost drivers, and what is unverified.
- A `README.md` in every module and blueprint directory, naming every input and output. A blueprint's
  README also has an "Operator permissions" section. `tests/unit/test_terraform_readmes.py` checks
  both.
- `docs/STATUS.md`, `CHANGELOG.md` (`[Unreleased]`) and, if the CLI changed, the render contract
  and [`cli/README.md`](../../cli/README.md), in the same pull request.
- Run `make docs` to regenerate `docs/matrices/providers.md`.

## Adding a deployment target type

A target type is a new way of running the products, with its own native bundle, renderer and
executor. It is a structural change: read the [ADRs](../adr/) and the architecture documents
first, and record the design decisions in a new ADR.

| Area | Files |
|---|---|
| Native bundle | a new top-level directory (as `containers/compose/`, `kubernetes/` and `ansible/` are), usable without Bastion, with a README that shows how to apply it by hand |
| Embedding | add the directory to `BUNDLE_DIRS` in [`cli/build.rs`](../../cli/build.rs) if it is not under an existing one |
| Render contract | a new section in [`docs/architecture/render-contract.md`](../architecture/render-contract.md): the parameter files the CLI writes and the keys it sets |
| Schema | the `target.type` enum (`compose`, `kubernetes`, `vm` today) and the target's own settings block in `schemas/ferrum-stack.v1alpha1.schema.json`, each field with a `description` for [`docs/stack-file.md`](../stack-file.md) (`make docs`) |
| Model | `TargetType` and the target settings in [`cli/src/model.rs`](../../cli/src/model.rs) |
| Validation | semantic rules in [`cli/src/validate.rs`](../../cli/src/validate.rs), each with a new BST code and a unit test in `cli/src/validate/tests.rs` |
| Render | a new `cli/src/render/<type>.rs`, wired into `cli/src/render/mod.rs` |
| Plan and execution | steps in [`cli/src/plan.rs`](../../cli/src/plan.rs); commands, verification, status, drift and destroy in [`cli/src/exec.rs`](../../cli/src/exec.rs), [`cli/src/deploy.rs`](../../cli/src/deploy.rs) and [`cli/src/app.rs`](../../cli/src/app.rs) |
| Secrets | how resolved values reach the target without touching argv or `rendered/` ([`cli/src/secretplan.rs`](../../cli/src/secretplan.rs), ADR-0006) |
| Init | the starter stack `init --target <type>` writes |
| Catalog | a `targets` entry in `catalog/providers.yaml` with `status: experimental` and its `tools`; the tool minimums in `catalog/dependencies.yaml` |
| Profiles | add the type to `supportedTargets` of the profiles that support it |
| Tests | unit tests, golden tests, an executor test with a fake runner (`cli/tests/executor.rs`), and an end-to-end script against the real platform |

Every external command runs with an argument vector (no shell strings) and an explicit timeout.
Contexts, workspaces and credentials are explicit, never taken from the environment's defaults.
Destructive steps act only on resources Bastion created and require confirmation.

## Checks before opening the pull request

```bash
make check          # every check of CI that needs no containers, with the tools installed here
make cli-test       # cargo fmt, clippy -D warnings, cargo test, cargo deny
make test-terraform # for infrastructure providers; part of make check
```

For a change that affects Compose or Kubernetes deployments, also run the end-to-end suites
that apply:

```bash
make e2e-compose        # the Compose bundle against real containers
make e2e-cli-compose    # the CLI against real Docker Compose
make e2e-kind           # the Kubernetes bundle on a throwaway kind cluster
make e2e-cli-kind       # the CLI on a throwaway kind cluster
```

`make check` skips tools that are not installed and lists them at the end; `STRICT=1 make check` makes a missing tool an
error.

## Changing a status

Statuses move only with evidence, and the pull request that moves one includes it:

| From | To | Evidence |
|---|---|---|
| `planned` | `experimental` | the artifacts exist and pass the static checks in CI |
| `experimental` | `partial` | a results file written by a test under `tests/`, naming the operations that ran against real infrastructure, referenced in the entry's `evidence`; plus a dated record under `docs/qualification/` |
| `partial` | `qualified` | the full lifecycle (provision where applicable, deploy, verify, upgrade, rollback, destroy) exercised end to end, by a CI job or a dated record under `docs/qualification/` |

The record format is in [qualification](../architecture/qualification.md#recording-evidence).
Nothing is `qualified` yet: upgrade and rollback are procedures on the stack file, not commands
(ADR-0011), and the one upgrade between real releases that was run
([record](../qualification/2026-12-26-suite-upgrade.md)) used local, throwaway deployments.
Downgrades need no evidence; make them as soon as a path is known to be broken. Update
`docs/STATUS.md` in the same change.
