# Hardening

What to set, and where, to run Bastion-managed environments with less exposure. Every item below
names a setting or behaviour that exists today; [secrets.md](secrets.md) covers where secret values
live, [shared-responsibility.md](shared-responsibility.md) what stays with you, and
[threat-model.md](threat-model.md) the threats each control answers.

Bastion holds no certification and makes no SOC 2, HIPAA, PCI DSS or FedRAMP claim. Following this
page does not make a deployment compliant with anything.

## The machine that runs Bastion

Bastion runs on an operator workstation or a CI runner. It installs no agent, opens no listener and
sends no telemetry, so that machine is the only place it acts from.

- Run a binary built from a reviewed commit of this repository. The catalog and bundles are embedded
  in the binary, so the binary decides which artifacts are deployable.
- Treat the state directory (`.bastion/` by default, `--state-dir`) as sensitive. It holds run
  history, deployed renders and secret values in `.bastion/secrets/<stack>/<env>/` (directory
  0700, files 0600): every `generate` value, Kubernetes targets included, and on Compose the env
  files and generated TLS. The CLI writes no `.gitignore`; add `.bastion/` to your
  repository's. Prefer an external secret source (`env`, `file`, `vault`, `sops`, a cloud secret
  manager) so nothing important lives there; protected environments already refuse `generate` for
  Compose and VM targets.
- In CI, use the platform's secret store or OIDC for cloud and secret-store credentials. The
  templates under `pipelines/` run `plan` without cloud identity and never echo credentials; give the
  deploying job a protected CI environment with required reviewers.
- Bastion passes only an allow-listed environment to the tools it runs (`PATH`, `HOME`, proxy and
  certificate variables, `KUBECONFIG` and a few others) plus what a step needs. No `COMPOSE_*`
  variable is passed: Compose is configured by the rendered `bastion.env` alone, the model the
  Compose ownership check reads. No `HELM_KUBE*` connection override, `HELM_NAMESPACE` or
  `HELM_DRIVER` (`HELM_DRIVER_SQL_CONNECTION_STRING`) is passed either: helm reads the cluster,
  namespace and release records that kubectl, the cluster identity check and the ownership
  checks read, through the same kubeconfig and context. Secrets reach tools
  through that environment or standard input, never through arguments. The GitHub Actions OIDC
  request variables (`ACTIONS_ID_TOKEN_REQUEST_URL`, `ACTIONS_ID_TOKEN_REQUEST_TOKEN`) reach only
  the OpenTofu commands of Azure managed infrastructure that uses OIDC (`ARM_USE_OIDC` or the
  backend's `use_oidc`), and the token is redacted from all output.
- Ctrl-C, SIGTERM or a closed terminal (SIGHUP) stops a run cleanly: the running tool receives one
  SIGINT, no further step or target starts, and the Kubernetes Lease is released (BST-6005). Prefer that to
  killing Bastion with SIGKILL, which leaves the tool running and the Lease held until it expires.
  A second interrupt kills the tool without waiting and exits 130; the Lease then also stays until
  it expires.
- Tools run without a terminal and cannot prompt. Put SSH host keys in `known_hosts` and make
  credentials available non-interactively before a run; Bastion never disables host key checking,
  so an unknown host fails at once (`BatchMode=yes`).

## The stack file

Commit `ferrum-stack.yaml` and `ferrum-stack.lock` and review changes to both like code. The lock
pins every artifact by digest or checksum; deploying commands refuse a missing or stale lock.

Mark every production environment `protected: true`. A protected environment:

- needs `--confirm <env>`, or the environment name typed at the prompt, to deploy (BST-5101) and never
  accepts `--update-lock`;
- needs `--allow-protected` as well as that confirmation to destroy (BST-5201, BST-5202);
- applies a saved infrastructure plan that destroys or replaces resources only with `--allow-destroy`
  or a second typed confirmation (BST-5105);
- refuses experimental profiles, target types and infrastructure providers without
  `--allow-experimental` (BST-5106);
- needs a remote state backend (`s3`, `azurerm`, `gcs`) for managed infrastructure (BST-3094);
- refuses generated secrets on Compose and VM targets, Foundry static auth, in-cluster evaluation
  databases on Kubernetes, and plaintext control-plane/data-plane gRPC;
- needs Edge admin TLS on Kubernetes targets that run Foundry or Nexus.

Also set:

- `maintenanceWindow` (`days`, `start`, `durationMinutes`; times are UTC): deployments outside it are
  refused unless `--ignore-maintenance-window` is given (BST-5102);
- `promotesFrom`: for every target of the source environment, the latest run that changed it must
  be a `deploy` or `apply` that used the same lock and deployed and verified that target in the
  same run (BST-5103). A later `provision`, `destroy` or failed deployment of the target, or one
  cut off before it recorded its end (every run journals its start), takes the evidence away
  until it is deployed and verified again; a run that only verified a target (a
  `deploy` of a VM fleet whose blueprint installs Edge) changes nothing. For such a fleet the
  infrastructure apply is the deployment, so its evidence is an `apply`. A run limited with
  `--target` counts only for the targets it ran. That record lives in the state directory, so run promotions from one state directory
  (for example a single CI workspace or a shared, access-controlled volume).

## Kubernetes targets

- Name `kubernetes.context` and `kubernetes.namespace` explicitly (BST-3060); Bastion never uses the
  current context.
- Bastion refuses to take over a namespace, Helm release, Secret, resources ConfigMap, ExternalSecret
  or Certificate that lacks this stack environment's ownership labels (BST-5301 to BST-5305), or to
  hand a controller a Secret it did not write for Bastion's object (BST-5306), and checks all of
  them before it changes anything. Deploy each stack environment into its own namespace.
- The rendered NetworkPolicies admit Edge's admin port only from Foundry and Nexus pods (BST-4107).
  Data-plane pods reach the control plane's gRPC port (50051) only, through Bastion's
  `ferrum-cp-grpc-from-dp` NetworkPolicy (`manifests/network-policies.yaml`). Data planes hold no
  control-plane admin credential. Beyond the CP/DP gRPC key and the gRPC CA they receive only the
  metrics bearer token and the basic-auth HMAC secret, when those are declared. Their admin JWT key is their
  own (`edgeDpAdminJwt`, Secret `ferrum-edge-dp-credentials`), and they never mount the admin TLS
  Secret (their admin API listens on loopback only). Foundry and Nexus accept traffic only from pods labelled
  `bastion.ferrumedge.com/<release>-client: "true"`: label your ingress controller, nothing else.
  A NetworkPolicy has effect only if the cluster's network plugin enforces it.
- Generated admin TLS (`admin.tls.mode: generated`) is for getting started: the CA key is discarded
  after issuance, so the certificate cannot be renewed by Bastion. Use `existing` or `cert-manager`
  with your own PKI for production.
- Enable etcd encryption at rest and restrict `get` on Secrets in the namespace.
- For registries you control, set `imageRegistryMirror` and `imagePullSecrets`; images stay pinned by
  digest.

## Compose targets

Compose targets are for evaluation and single hosts.

- Ports bind to `127.0.0.1` unless you set `compose.bindAddress`. Bind to a public address only
  behind a firewall that admits the proxy ports, never the admin port.
- Anyone who can reach the Docker daemon can read every container's environment, and so every
  secret. Treat Docker socket access as root access.

## VM targets (Ansible)

- The `ferrum_host` role records the owning stack, environment and target in
  `/etc/ferrum/bastion.json` and refuses a host recorded for another one; take a host over only
  deliberately (`-e bastion_adopt_host=true`).
- Secret values are written to `<config dir>/<product>.secrets.env` (owner and group root,
  mode 0600, `no_log`); systemd reads it as root, and no service account can. Edge, Foundry and
  Nexus each run as an account of their own. Encrypt the disk and restrict who can log in.
- `<config dir>/.bastion-service-<product>.json` (owner and group root, mode 0600) records which
  files the running service was started with, as HMAC-SHA256 digests with a random key of their own.
  It holds no secret value, but whoever can read it can test guesses of a weak secret.
- Data-plane hosts hold none of the control plane's admin credentials: their admin JWT key is their
  own (`edgeDpAdminJwt`), and they get neither the viewer key nor the database URL. The admin API of
  the control plane does not need to be reachable from them.
- Stack values that reach the inventory or group_vars may not contain Jinja delimiters (BST-3018),
  so a stack value cannot run code on the Ansible controller.
- OS patching, SSH access control and the host firewall are yours.

## Cloud blueprints

- Keep state in an encrypted remote backend. Providers can record sensitive attributes in state even
  when Bastion passes only references.
- The fleet blueprints keep Edge's admin API on loopback by default (for example `aws-vm-fleet`
  `admin_ingress_cidrs = []`, with Session Manager port forwarding). If you open it, list only
  operator networks: the CIDR guard rejects prefixes shorter than `/8` (IPv4) or `/32` (IPv6), but a
  `/8` is still very wide.
- `aws-vm-fleet` creates an internal load balancer by default (`lb_internal = true`); choose an
  internet-facing one deliberately.
- Database TLS defaults that do not verify the server certificate, and how to tighten them, are
  listed in [shared-responsibility.md](shared-responsibility.md#known-limitations-the-customer-tightens).

## Gateway configuration

Bastion never writes gateway resources (proxies, consumers, upstreams, plugin configs; ADR-0005).
Restrict who can call Edge's admin API and who can change the repository GitForgeOps reconciles
from: that is where routing and authentication policy change.

## Checklist

- [ ] Production environments are `protected: true`, with `maintenanceWindow` and `promotesFrom`.
- [ ] No `generate` secrets outside evaluation; secret sources are stores you operate.
- [ ] `ferrum-stack.yaml` and `ferrum-stack.lock` are committed and reviewed.
- [ ] The state directory is on an encrypted disk with restricted access, or in CI workspace storage
      that is discarded after the run.
- [ ] Remote, encrypted Terraform/OpenTofu state for managed infrastructure.
- [ ] Edge admin API reachable only from Foundry, Nexus and operator networks.
- [ ] Admin and frontend TLS from your own PKI in production.
- [ ] Kubernetes: explicit context and namespace, NetworkPolicy enforcement, etcd encryption, Secret
      RBAC.
- [ ] Database backups and restore tests run with the database service's own tools (ADR-0011).
