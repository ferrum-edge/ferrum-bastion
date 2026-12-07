# Terraform / OpenTofu

Provider-native infrastructure for the Ferrum suite. There is no cross-cloud abstraction
(render contract section 5): each provider has small modules in its own vocabulary, plus runnable
root configurations ("blueprints"). OpenTofu (`tofu`) is the default tool. Terraform works as
well; `infrastructure.tool` in the stack file selects it.

Status of every module and blueprint: **experimental**. They are validated offline (`tofu
validate`, mocked `tofu test`, checkov, trivy), with no recorded real-cloud qualification yet
(ADR-0009, `docs/STATUS.md`).

## Layout

```
terraform/
  modules/
    common/edge-cloud-init/        cloud-init for Edge on any VM (binary + sha256, canonical unit)
    aws/                           network-lookup-or-create, edge-vm-fleet, rds-postgres, dns
    azure/                         see the module READMEs
    gcp/                           see the module READMEs
  blueprints/
    aws-vm-fleet/  aws-rds-postgres/
    azure-vmss-fleet/  azure-postgres-flexible/
    gcp-mig-fleet/  gcp-cloudsql-postgres/
  .tflint.hcl                      TFLint rulesets (CI)
```

Blueprints call modules through **relative paths** (`../../modules/<provider>/...`). The fleet
modules in turn call `../../common/edge-cloud-init`. `ferrum-bastion render` keeps this layout:
the blueprint lands in `infrastructure/blueprints/<blueprint>/` (the working directory) next to
`infrastructure/modules/`. Keep the same relative layout when copying the files by hand.

## Contract with the CLI (render contract section 5)

Every blueprint accepts these common variables and may ignore the ones that do not apply:

| Variable | Meaning |
|---|---|
| `stack_name`, `environment` | Stack metadata |
| `region` | Region or location |
| `labels` | Extra tags/labels. Each blueprint always sets `managed-by = ferrum-bastion`, `bastion-stack` and `bastion-environment`, and these cannot be overridden. |
| `ferrum_edge_image` | Digest-pinned image (container blueprints) |
| `ferrum_edge_version`, `ferrum_edge_binary_sha256` | Release binary and checksum per architecture (VM blueprints) |
| `enable_http3` | Open UDP on the HTTPS port end to end |

Outputs read by the CLI:

| Output | Meaning |
|---|---|
| `gateway_endpoints` | List of `{name, address, port, protocol}` |
| `database_url_secret_ref` | Provider-native secret reference (never the value) |
| `ansible_inventory` | Group → host list (VM fleets) |

The CLI writes `bastion.auto.tfvars.json` (common variables plus `infrastructure.variables`
verbatim) and `backend.tf` when the stack declares a backend. State and its locking belong to the
customer (ADR-0008). The generated README runs `init`, `plan -out` and `apply <plan file>`;
review the plan before applying.

## Security rules for all modules

- **Secrets are references** (ADR-0006).
  - No secret value is stored in Terraform state.
  - AWS never writes one: RDS manages the master password (`manage_master_user_password`), and the
    URL secret is created empty.
  - Other providers use their own mechanisms (for example write-only arguments); see their module
    READMEs.
  - Edge reads its secrets at startup through native suffixes (`_AWS`, `_AZURE`, `_GCP`, `_VAULT`)
    with the host's cloud identity.
- **Least privilege.** The instance identity can read only the secrets it is given.
- **Nothing is exposed by default.**
  - The admin API stays on loopback.
  - SSH is closed.
  - Instances get no public IPs.
  - Proxy ingress CIDRs must be given explicitly.
- **Brownfield first** (ADR-0008). Pass existing network, database and DNS zone IDs; those
  resources are then looked up, never modified. Created resources carry the ownership tags.

## Checks

```sh
tests/terraform/common     # tofu test: edge-cloud-init (no providers)
tests/terraform/aws/run.sh # fmt, validate, mocked tofu test, static guards, shellcheck, checkov, trivy, cfn-lint
tests/terraform/azure/run.sh
tests/terraform/gcp/run.sh
make lint-terraform        # tofu fmt -check + validate for every directory with .tf files
```

`.tflint.hcl` is not used by `make lint`; CI runs it where TFLint is installed:

```sh
tflint --chdir=terraform --config="$PWD/terraform/.tflint.hcl" --init
tflint --chdir=terraform --config="$PWD/terraform/.tflint.hcl" --recursive
```

Real-cloud runs are opt-in and documented per provider (AWS:
`tests/terraform/aws/REAL_CLOUD.md`).
