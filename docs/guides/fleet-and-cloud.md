# VM fleets and cloud blueprints

This guide covers the two ways Bastion runs Ferrum Edge on virtual machines:

1. **Hosts you already run**, configured with Ansible over SSH (`type: vm` with `vm.hosts` or
   `vm.inventoryFile`).
2. **Instances a Terraform/OpenTofu blueprint creates** on AWS, Azure or Google Cloud
   (`type: vm` with `infrastructure:` and no hosts). The instances install Edge themselves through
   cloud-init.

It also covers the database blueprints (`aws-rds-postgres`, `azure-postgres-flexible`,
`gcp-cloudsql-postgres`) and the safeguards around anything that costs money.

## Read this first: what has and has not run

| Area | Status ([`docs/matrices/providers.md`](../matrices/providers.md)) | What exists as evidence |
|---|---|---|
| VM target (Ansible, systemd) | see the matrix | Two sources. **1.** `tests/integration/ansible`: the Ansible roles converged into a systemd container (Ubuntu 24.04, binary install, file mode). It runs in CI; its last recorded run on a workstation is of 2027-01-01 with suite 2027.01.0 ([record](../qualification/2027-01-01-local.md)). **2.** By hand, not in CI: the CLI's VM deploy path over SSH against two such containers, a control plane with Foundry and Nexus and a data plane, in the suite-upgrade rehearsals ([to 2026.12.2](../qualification/2026-12-29-suite-upgrade.md), [to 2026.12.3](../qualification/2026-12-30-suite-upgrade.md), [to 2027.01.0](../qualification/2027-01-01-suite-upgrade.md)). CI covers that path with a fake command runner only. |
| AWS (`aws-vm-fleet`, `aws-rds-postgres`) | experimental | `tofu validate`, mocked `tofu test`, checkov, trivy, cfn-lint (`tests/terraform/aws/run.sh`) |
| Azure (`azure-vmss-fleet`, `azure-postgres-flexible`) | experimental | `tofu validate`, mocked `tofu test`, checkov, trivy (`tests/terraform/azure/run.sh`) |
| Google Cloud (`gcp-mig-fleet`, `gcp-cloudsql-postgres`) | experimental | `tofu validate`, mocked `tofu test`, checkov, trivy (`tests/terraform/gcp/run.sh`) |
| OCI, DigitalOcean, Hetzner, Akamai, OpenShift, Rancher, K3s, RKE2, vSphere, Proxmox, OpenStack, Nomad | planned | none; the CLI refuses them |

**No real-cloud qualification has run.** No blueprint has been applied to a real AWS account,
Azure subscription or Google Cloud project by this project, and no results file records one. The
provider pages list what is unverified: [AWS](../providers/aws.md), [Azure](../providers/azure.md),
[GCP](../providers/gcp.md). Real-cloud runs are manual and opt-in: the manually dispatched
`cloud-qualification` workflow and its safeguards (fixed sizes, a time-to-live, required
reviewers, unconditional teardown) are described in
[`docs/qualification/README.md`](../qualification/README.md), and
[`tests/terraform/aws/REAL_CLOUD.md`](../../tests/terraform/aws/REAL_CLOUD.md) describes a first
AWS run by hand.

`validate` prints BST-2014 for every target type or provider whose catalog status is
`experimental`, and refuses `planned` and `unsupported` ones.

## Spending safeguards

Nothing billable is created without an explicit `provision` or `apply` confirmation:

- `validate`, `lock`, `render`, `plan`, `inventory` and `catalog` work only on local files. They
  call no cloud or cluster API.
- `deploy` never runs `tofu`/`terraform`. Infrastructure steps run only in `provision` and `apply`.
- `provision` (and the first half of `apply`) runs `tofu init` and `tofu plan -out=bastion-<run-id>.tfplan`,
  prints a summary of the plan (with a warning when the plan destroys resources), and applies it
  only after confirmation:
  - outside protected environments the confirmation comes after the plan: you type the
    environment name interactively, or pass `--yes` or `--confirm <env>`; otherwise the run stops
    with BST-5104 (exit 5) before anything is applied;
  - in a protected environment the confirmation comes first, before `tofu init` and `tofu plan`:
    `--confirm <env>` or the typed name, never `--yes` (BST-5101, exit 5). After the plan the run
    stops again only for a saved plan that destroys or replaces resources, or whose summary cannot
    be read: it then needs the typed name again, or `--allow-destroy` (BST-5105, exit 5).
- A protected environment refuses experimental components (an experimental profile, target type,
  or infrastructure provider being applied) unless `--allow-experimental` is given (BST-5106,
  exit 5). Every cloud provider is `experimental` today.
- After confirmation the CLI applies exactly the plan file this run saved
  (`tofu apply bastion-<run-id>.tfplan`), not a fresh plan and never another run's plan, then
  removes the file (a saved plan can hold sensitive values). Before applying it, it reads the plan
  (`tofu show -json`, never printed) and refuses a state that belongs to another stack,
  environment or target: one whose ownership output or any resource names another owner, or a
  plan that changes a resource tagged for another one (BST-5204). An empty state passes; a
  non-empty state with no ownership at all passes only for a plan that merely creates (BST-5205
  otherwise). This catches a second stack file pointed at another deployment's state key. A resumed run (`--resume`) plans
  again and passes the same gates before it applies, unless its apply already succeeded.
- `destroy` runs `tofu plan -destroy` and applies it only after `--confirm <env>` (and
  `--allow-protected` for protected environments). That removes the target's whole blueprint,
  including any database, disks and load balancer; there is no variant that keeps data. So a
  target with managed infrastructure also needs `--delete-data`: without it, `destroy` refuses
  before any prompt or removal (BST-5203, exit 5). Use `--target` to destroy only other targets.
  Before applying the destroy plan it checks the plan's state: the blueprint's ownership output
  must name this stack, environment and target, and no resource to delete may be tagged for
  another one (BST-5204); a state whose owner cannot be established is not destroyed (BST-5205). Two targets
  of a stack may not share a remote state (BST-3025).
  Targets with `ownership: existing` render no infrastructure and are never touched.
- Blueprints are brownfield first: pass the IDs of networks, databases and DNS zones you already
  have and they are looked up, not created or modified. Everything a blueprint creates
  is tagged `managed-by = ferrum-bastion`, `bastion-stack`, `bastion-environment`, `bastion-target`
  where the provider supports it. On Google Cloud, networks, Cloud NAT, firewall rules and some other
  resources take no labels; find them by name prefix.
- DNS records in an existing zone: the AWS (Route 53, `allow_overwrite` not set) and Azure DNS
  records fail to create when a record of that name already exists (import it to adopt it). The
  GCP record (`google_dns_record_set`) is authoritative and would replace an existing A record set
  of that name, and destroy deletes it, so `gcp-mig-fleet` refuses `dns_managed_zone` unless
  `dns_record_replaces_existing = true` acknowledges that.
- Bastion never creates the state backend; `backend.tf` only points at the one you declare.
  `backend.config` takes only the documented non-secret parameters of the backend type (for
  example `bucket`, `key`, `region`, `encrypt`, `use_lockfile`, `profile`, `role_arn` for s3;
  `storage_account_name`, `container_name`, `key`, `use_oidc`, `use_azuread_auth` for azurerm;
  `bucket`, `prefix`, `impersonate_service_account` for gcs). `backend.tf` is a generated file
  you may share or commit, so credential parameters (`access_key`, `secret_key`, `token`,
  `sas_token`, `client_secret`, `credentials`, `access_token`, customer-provided encryption keys
  and the like) are refused (BST-3023), and so is any key Bastion does not know (BST-3024).
  Authenticate the backend natively instead: a profile or role, OIDC, a managed identity,
  application default credentials, or the provider's environment variables.

Cost drivers per provider are listed on the provider pages and per profile in
[`docs/profiles.md`](../profiles.md). Bastion does not estimate costs.

## Hosts you already run (Ansible)

Starting point: [`examples/vm-gateway`](../../examples/vm-gateway/ferrum-stack.yaml), a
standalone Edge in file mode on two hosts per data center.

```yaml
targets:
  - name: dc1
    type: vm
    vm:
      installMethod: binary   # sha256-verified release binary under the canonical systemd unit
      hosts:
        - {name: gw-1, address: 10.20.0.11, user: ubuntu}
        - {name: gw-2, address: 10.20.0.12, user: ubuntu}
```

`vm.inventoryFile` can name an existing Ansible inventory instead of `hosts` (exactly one of the
two, BST-3062). Bastion then writes its group variables next to the playbooks
(`playbooks/group_vars/`), where Ansible finds them whatever the inventory's location. Normal
Ansible precedence applies: they override your inventory's `group_vars/all`, but a group or host
variable of your inventory (`group_vars/ferrum_edge/`, `host_vars/`) still overrides them, so do
not set the variables Bastion writes there.
In cp-dp mode Bastion derives the data planes' `ferrum_edge_cp_grpc_urls` from inline
control-plane `vm.hosts` only. With an inventory file for the control plane, set
`ferrum_edge_cp_grpc_urls` for the `ferrum_dp` hosts in your inventory: Bastion then leaves it
out of `playbooks/group_vars/ferrum_dp/`. A Kubernetes data-plane target, or a VM data-plane
target with inline hosts, cannot read that inventory and needs a control plane with inline
`vm.hosts` (BST-3072).
`installMethod` is `binary` or `container`.

```bash
export FERRUM_EDGE_ADMIN_JWT=... FERRUM_EDGE_BASIC_AUTH_HMAC=... FERRUM_EDGE_METRICS_BEARER=...
ferrum-bastion lock
ferrum-bastion plan --env staging
ferrum-bastion deploy --env staging
ferrum-bastion verify --env staging
```

What happens per target:

- The secrets step resolves the stack's references and passes them to `ansible-playbook` only as
  `BASTION_SECRET_<NAME>` environment variables (for example `BASTION_SECRET_EDGE_ADMIN_JWT`). On
  the hosts they land in `/etc/ferrum/<service>.secrets.env` (mode 0600, owner and group root).
  In cp-dp mode a data-plane host gets an admin JWT key of its own (`edgeDpAdminJwt`, required;
  `BASTION_SECRET_EDGE_DP_ADMIN_JWT`), never the control plane's admin or viewer key.
- `deploy` runs `ansible-playbook -i inventory.yml playbooks/site.yml`; `verify` runs
  `playbooks/verify.yml`.
- `destroy --env <env> --confirm <env>` runs `playbooks/remove.yml`, which acts only on hosts whose
  `/etc/ferrum/bastion.json` records this stack, environment and target as `managed`. A record of this
  stack and environment without a target is accepted only for a host this target's earlier runs
  verified. It keeps the
  data directories, marked as this stack's; a later `destroy --delete-data` deletes them through those
  markers once the record is gone, and refuses a host whose data is unmarked or another stack's,
  or that holds a Ferrum installation Bastion did not record.
- `drift` reports VM hosts as `not-checked`, and `status` lists the hosts without querying them.
  The bundle's own `playbooks/drift.yml --check --diff` is the manual drift check.
- Protected environments refuse `generate` secrets on VM targets (BST-3031): use `env`, `file`,
  `vault`, `sops` or a cloud secret store.

Limits worth knowing before you plan a fleet:

- The CLI does not render frontend TLS for VM hosts (BST-3017, warning) or admin TLS material
  (BST-4109, warning).
- cp-dp on VM control planes runs CP/DP gRPC in plaintext only: `grpcTls.mode: disabled` in a
  non-protected environment, where Bastion sets `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT=true` on the VM hosts
  (Edge refuses plaintext config sync on a non-loopback address without it). Bastion installs no gRPC
  certificate on VM hosts, so `validate` refuses any other `grpcTls` mode with a VM control plane
  (BST-3088), and protected environments, which refuse plaintext (BST-3033), cannot run a VM control
  plane yet. Data planes a blueprint installs get no Bastion-rendered settings: put
  `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT=true` in the blueprint's `edge_env` with the CP URLs. `destroy`
  still accepts a stack BST-3088 refuses, so an earlier deployment of it can be removed.
- VM targets have no Bastion-managed database (BST-3069, from `validate`). Database mode needs a
  referenced database with a `url` secret reference.
- CI converges the binary install method in file mode. A second job converges Edge's container method in database mode,
  Foundry and Nexus on Docker (first run
  [2027-01-01](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/53193436430)). Both use Ubuntu 24.04.
  Control plane, data plane, Foundry and Nexus ran by hand on systemd containers
  ([record](../qualification/2027-01-01-suite-upgrade.md)).
  RHEL and the dynamic inventory examples are lint- and syntax-checked only (`ansible/README.md`).

Rollouts across data centers use waves. The example's protected `production` environment rolls
`dc1` first, then `dc2`, and stops on the first failure:

```yaml
rollout: {waves: [[dc1], [dc2]], haltOnFailure: true}
```

Targets inside one wave run in parallel up to `rollout.maxParallel` (or `--max-parallel`). A
failure stops later waves when `haltOnFailure` is true (the default) and never changes other
environments. When some targets succeed and others fail, the exit code is 4.

## Instances a blueprint creates (AWS, Azure, Google Cloud)

Starting point: [`examples/aws-vm-fleet`](../../examples/aws-vm-fleet/ferrum-stack.yaml). A `vm`
target with managed infrastructure and no hosts is "blueprint-installed": the blueprint creates
the instances, and cloud-init installs the sha256-verified Edge release binary under the canonical
systemd unit. Bastion provisions it, does not run Ansible and does not deliver `spec.secrets` to
the instances (BST-3073, warning). Edge settings and secret references for those instances are
blueprint variables instead.

```yaml
- name: eu-west-1
  type: vm
  region: eu-west-1             # the blueprint's `region` variable (the backend's region is separate)
  infrastructure:
    provider: aws               # aws | azure | gcp
    ownership: managed          # managed: Bastion runs the blueprint; existing: renders nothing
    blueprint: aws-vm-fleet     # must be a blueprint of that provider in the catalog (BST-2016)
    tool: tofu                  # or terraform
    backend:                    # optional; Bastion writes backend.tf but never creates the backend
      type: s3
      config: {bucket: example-tofu-state, key: ferrum/shop/staging/eu-west-1.tfstate, region: eu-west-1, encrypt: true, use_lockfile: true}
    variables:                  # passed through verbatim, in the provider's own vocabulary
      vpc_id: vpc-0123456789abcdef0
      private_subnet_ids: [subnet-0aaaaaaaaaaaaaaa1, subnet-0aaaaaaaaaaaaaaa2, subnet-0aaaaaaaaaaaaaaa3]
      # ...
```

| Provider | Fleet blueprint | Database blueprint | Read before use |
|---|---|---|---|
| AWS | `aws-vm-fleet`: EC2 Auto Scaling group behind an NLB (TCP/TCP_UDP passthrough), optional RDS and Route 53 | `aws-rds-postgres`: RDS for PostgreSQL plus an empty URL secret, for Edge running elsewhere (for example EKS) | [`docs/providers/aws.md`](../providers/aws.md), [blueprint](../../terraform/blueprints/aws-vm-fleet/README.md), [blueprint](../../terraform/blueprints/aws-rds-postgres/README.md) |
| Azure | `azure-vmss-fleet`: VM Scale Set behind a Standard Load Balancer | `azure-postgres-flexible`: private PostgreSQL Flexible Server | [`docs/providers/azure.md`](../providers/azure.md), [blueprint](../../terraform/blueprints/azure-vmss-fleet/README.md), [blueprint](../../terraform/blueprints/azure-postgres-flexible/README.md) |
| Google Cloud | `gcp-mig-fleet`: regional managed instance group behind a regional external passthrough NLB | `gcp-cloudsql-postgres`: private-IP Cloud SQL for PostgreSQL | [`docs/providers/gcp.md`](../providers/gcp.md), [blueprint](../../terraform/blueprints/gcp-mig-fleet/README.md), [blueprint](../../terraform/blueprints/gcp-cloudsql-postgres/README.md) |

Bastion has no cross-cloud abstraction (ADR-0008). `infrastructure.variables` are the blueprint's
own inputs; their names and meaning are in each blueprint README. `validate` does not check them:
a missing required variable surfaces in `tofu plan` during `provision`. The common variables
(`stack_name`, `environment`, `target_name`, `region`, `labels`, `ferrum_edge_image`,
`ferrum_edge_version`, `ferrum_edge_binary_sha256`, `enable_http3`) are set by Bastion and may not be
overridden in `variables` (BST-3093). `region` comes from the target's own `region` field, never from
the backend's: every blueprint requires it, so set it on each target with managed infrastructure.

### Provision, deploy, verify, destroy

```bash
ferrum-bastion lock
ferrum-bastion plan --env staging        # local only: shows infra-init, infra-plan, infra-apply, verify
ferrum-bastion provision --env staging   # tofu init + plan, summary, confirmation, apply of the saved plan
ferrum-bastion verify --env staging      # checks the blueprint's gateway_endpoints output
ferrum-bastion destroy --env staging --confirm staging --delete-data   # the whole blueprint
```

`examples/aws-vm-fleet` sets `lb_internal: true` (an internal NLB, also the blueprint's
default). From outside that network, `verify` reports every endpoint `skipped`: a target in which
no check passed and at least one was skipped is not verified, never `ok`, and `verify` exits 4.
Verify from inside the network.

The blueprint's HTTPS listener is on by default (`enable_https_listener`), and its plan refuses it
without frontend TLS. The example therefore passes `FERRUM_FRONTEND_TLS_CERT_SOURCE` /
`FERRUM_FRONTEND_TLS_KEY_SOURCE` (`aws://` Secrets Manager references) in `edge_env` and lists that
secret in `secret_arns`: replace the placeholder account and secret names with yours. For an
HTTP-only fleet, set `enable_https_listener: false` and remove both TLS sources and that ARN, so
the instances are not pointed at a certificate secret that does not exist.

`apply --env <env>` is `provision` followed by `deploy` (and its verification) in one run, with the
same confirmation before anything is applied.

`render` shows exactly what would run, without credentials:

```text
rendered/<stack>/<env>/<target>/
  README.md                                         the tofu commands to run by hand
  infrastructure/blueprints/<blueprint>/            working directory (copied blueprint)
    bastion.auto.tfvars.json                        common variables + infrastructure.variables
    backend.tf                                      only when the stack declares a backend
  infrastructure/modules/                           the modules, same relative layout
```

Every `tofu` call runs with `-input=false`, `TF_IN_AUTOMATION=1` and the `default` workspace, in
that working directory. Cloud credentials come from your normal provider configuration (AWS
profile or SSO, Azure CLI login or `ARM_*`, Application Default Credentials); Bastion never stores
them. For Azure with GitHub Actions OIDC (`ARM_USE_OIDC=true` or the azurerm backend's
`use_oidc: true`), the `tofu` commands of that target also receive `ACTIONS_ID_TOKEN_REQUEST_URL`
and `ACTIONS_ID_TOKEN_REQUEST_TOKEN`, which the azurerm provider and backend use to fetch the ID
token; no other command does. `provision` saves the blueprint outputs (`tofu output -json`, sensitive values left out) and
`status` shows them as they are, but the only output the CLI uses is `gateway_endpoints` (for
`verify`, Anvil acceptance and the proxy URL). Outputs such as `database_url_secret_ref` and
`ansible_inventory` are for you; Bastion does not read them.

The Azure and Google Cloud blueprints need OpenTofu or Terraform 1.11 or later. That is newer than
the catalog minimum that `doctor` checks (`tofu` 1.8, `terraform` 1.6), so `doctor` can pass where
`tofu init` then refuses the version.

### Things the blueprints do on purpose

- **No port translation in front of Edge.** Load balancers forward to the same port Edge listens on
  (80/443 by default), because Edge advertises HTTP/3 as `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`.
  cloud-init lowers `net.ipv4.ip_unprivileged_port_start` so the unprivileged `ferrum` user can bind
  them.
- **Nothing exposed by default.** The admin API stays on loopback, SSH is closed, instances get no
  public IP, and proxy ingress CIDRs must be given explicitly.
- **Secrets are references.** On AWS no secret value enters Terraform state (RDS manages the master
  password; the URL secret is created empty). Azure and GCP use write-only arguments for
  passwords they create. Edge resolves `_AWS` and `_GCP` references with the instance identity;
  on Azure a boot-time helper reads Key Vault with the managed identity and hands Edge `_FILE`
  settings, because Edge's `_AZURE` supports only service-principal credentials.

Details and every unverified assumption: [`terraform/README.md`](../../terraform/README.md) and
the provider pages.

## Managed Kubernetes (EKS, AKS, GKE)

There is no cluster blueprint. Deploy to an existing managed cluster with the Kubernetes target
([guide](getting-started-kubernetes.md)), optionally with a database blueprint for the managed
database. The provider pages describe identity (IRSA, EKS Pod Identity, workload identity), load
balancer annotations and HTTP/3 port rules for each service. None of it has been exercised on a
managed cluster by this project.

## See also

- [Render contract](../architecture/render-contract.md), sections 4 and 5
- [Ansible bundle](../../ansible/README.md)
- [Qualification statuses](../architecture/qualification.md)
- [Troubleshooting](troubleshooting.md)
