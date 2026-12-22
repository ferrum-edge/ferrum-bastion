# `edge-cloud-init` (common)

Renders a `#cloud-config` document that installs **Ferrum Edge from the pinned release binary** and
runs it under the canonical systemd unit. Provider-neutral: no providers, no resources. Consumed by
`terraform/modules/aws/edge-vm-fleet`, the Azure VMSS and the GCP MIG modules, and
`cloud-native/aws/edge-single-instance.yaml` (rendered copy).

Status: **experimental** (ADR-0009) — static tests only (`tests/terraform/common`), never booted by CI.

## What the instance does at first boot

1. `write_files` (all base64, so bytes survive YAML exactly):
   | Path | Mode | Content |
   |---|---|---|
   | `/etc/ferrum/ferrum-edge.env` | `0600 root:root` → `0640 root:ferrum` | `env` + `secret_env` + module-owned keys, `KEY="value"`, sorted |
   | `/etc/ferrum/config.yaml` | `0600` → `0640 root:ferrum` | file mode only: `resources_yaml` (or the upstream chart's minimal document) |
   | `/etc/ferrum/bastion.json` | `0644` | host ownership record (render contract section 7) |
   | `/etc/systemd/system/ferrum-edge.service` | `0644` | **byte-for-byte** `vm/systemd/ferrum-edge.service` (copy in `files/`, parity enforced by `tests/terraform/common`) |
   | `/etc/sysctl.d/90-ferrum-edge.conf` | `0644` | `docs/infrastructure_sizing.md` OS-level tuning, plus the reserved listener ports and, for a listener below 1024, `ip_unprivileged_port_start` (see "Listener ports") |
   | `/usr/local/sbin/ferrum-edge-install` | `0700` | install script (`templates/ferrum-edge-install.sh.tftpl`) |
   When a listener port is below 1024, `bootcmd` also runs
   `sysctl -w net.ipv4.ip_unprivileged_port_start=<lowest port>` early on every boot.
2. `runcmd` runs the install script, which fails the boot step (non-zero) on any error:
   - refuses unknown architectures and glibc older than 2.34 (release binaries are glibc-only);
   - creates the `ferrum` system group/user (no login shell), with UID/GID 65532 when they are free;
   - downloads `<binary_url_base>ferrum-edge-linux-<x86_64|aarch64>` over HTTPS only (10 attempts,
     linear back-off, 900 s per attempt), **verifies the pinned sha256 before installing** and
     refuses to install on mismatch; an already-installed binary with the right digest is kept;
   - installs `/usr/local/bin/ferrum-edge` (`0755 root:root`), applies the sysctls,
     `systemctl daemon-reload && systemctl enable ferrum-edge && systemctl restart ferrum-edge`.

File descriptor limits come from the unit (`LimitNOFILE=65536`, matching the 65,536+ guidance).

## Interface

| Variable | Type | Default | Notes |
|---|---|---|---|
| `ferrum_edge_version` | string | — | e.g. `1.0.1` |
| `binary_url_base` | string | `https://github.com/ferrum-edge/ferrum-edge/releases/download/v{version}/` | `{version}` is substituted; `null`/`""` = default; must be `https://…/` |
| `binary_sha256` | map(string) | — | keys `x86_64` / `aarch64`, 64 lower-case hex |
| `mode` | string | — | `file` \| `database` \| `dp` |
| `namespace` | string | `ferrum` | `FERRUM_NAMESPACE` |
| `env` | map(string) | `{}` | non-secret settings (`FERRUM_*`, plus SDK vars such as `AWS_REGION`) |
| `secret_env` | map(string) | `{}` | `<NAME>_AWS\|_AZURE\|_GCP\|_VAULT` → provider **reference** |
| `resources_yaml` | string | `""` | file mode document |
| `enable_http3` | bool | `false` | sets `FERRUM_ENABLE_HTTP3=true` |
| `stack_name`, `environment` | string | — | DNS labels, recorded in `bastion.json` |
| `lock_digest` | string | `""` | optional, additive |

| Output | Notes |
|---|---|
| `user_data` | cloud-config string |
| `user_data_base64` | `base64encode(user_data)` |
| `user_data_base64gzip` | additive: `base64gzip(user_data)`; cloud-init decompresses gzip (EC2 limit is 16 KiB raw) |
| `missing_required_settings` | additive: required settings absent for the mode (database: admin JWT + DB URL refs + `FERRUM_DB_TYPE`; dp: admin JWT + CP/DP JWT refs + `FERRUM_DP_CP_GRPC_URLS`) |
| `listener_ports` | additive: `FERRUM_PROXY_HTTP_PORT`, `FERRUM_PROXY_HTTPS_PORT`, `FERRUM_ADMIN_HTTP_PORT`, `FERRUM_ADMIN_HTTPS_PORT` as Edge will bind them (env value or Edge default; `0` = disabled) and `unprivileged_port_start` (the sysctl value, or `null`) |

### Listener ports

The module reads the listener ports from `env` (Edge defaults 8000, 8443, 9000 and 9443,
docs/configuration.md:127-128, 176-177; `0` disables a listener, docs/configuration.md:12-13).
- `net.ipv4.ip_local_reserved_ports` lists exactly the active ports.
- When the lowest active port is below 1024, `net.ipv4.ip_unprivileged_port_start` is lowered to
  it. This applies through the sysctl file, `bootcmd` and the install script. The canonical unit
  runs Edge as the unprivileged `ferrum` user with an empty capability set, so this sysctl is how
  it binds 80/443. It also lets any other local user bind ports from that number up, which is
  acceptable on a dedicated gateway host.

Behind a passthrough load balancer, listen on the **public** ports
(`FERRUM_PROXY_HTTP_PORT=80`, `FERRUM_PROXY_HTTPS_PORT=443`) and map the load balancer 1:1. Edge
advertises HTTP/3 as `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (ferrum-edge docs/http3.md:45-46).
With a 443 → 8443 translation, clients would try QUIC on UDP 8443 at the load balancer, and
HTTP/3 would never be used. The AWS, Azure and GCP fleet modules default to 80/443.

### Plan-time refusals (fail closed)

- `env` must not contain secret base names (`FERRUM_ADMIN_JWT_SECRET`, `FERRUM_DB_URL`,
  `FERRUM_CP_DP_GRPC_JWT_SECRET`, `FERRUM_BASIC_AUTH_HMAC_SECRET`, `FERRUM_METRICS_BEARER_TOKEN`,
  `FERRUM_PLUGIN_SECRET_*`, …): user data and Terraform state are not secret stores (ADR-0006).
- `env`/`secret_env` must not set `FERRUM_MODE`, `FERRUM_NAMESPACE`, `FERRUM_ENABLE_HTTP3`,
  `FERRUM_FILE_CONFIG_PATH`.
- A base variable plus a suffixed source (or two suffixes) for the same key is refused — Edge would
  refuse to start with "Multiple secret sources" (`docs/cli.md`, External secret resolution).
- `env` must not contain secret-backend credentials (`AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`,
  `AZURE_CLIENT_SECRET`, `VAULT_TOKEN`).
- Port settings in `env` must be integers from 0 to 65535.
- `secret_env` values must match the documented reference format per suffix
  (`FEATURES.md`, Secrets Management → Backend Authentication):
  `_AWS` `<secret-name-or-arn>[#<json_key>]`, `_AZURE` `https://<vault>.vault.azure.net/secrets/<name>[/<version>]`,
  `_GCP` `projects/<p>/secrets/<s>/versions/<v>`, `_VAULT` `<mount>/data/<path>[#<key>]`.

### Secret references, not values

Native-suffix references go into `ferrum-edge.env` because they are references. Edge resolves them
at startup and then removes the suffixed variables from its environment (`FEATURES.md`). How Edge
authenticates depends on the backend (ferrum-edge v1.0.1, FEATURES.md "Backend Authentication"):

| Suffix | Credentials Edge uses | Host identity? |
|---|---|---|
| `_AWS` | AWS default credential chain: EC2 instance profile, IRSA, or env/profile (`src/secrets/aws.rs:19`) | Yes |
| `_GCP` | Application Default Credentials: metadata server service account, or `GOOGLE_APPLICATION_CREDENTIALS` (`src/secrets/gcp.rs:3-6`) | Yes |
| `_AZURE` | Service principal only, through `ClientSecretCredential` with `AZURE_TENANT_ID`, `AZURE_CLIENT_ID` and `AZURE_CLIENT_SECRET` (`src/secrets/azure.rs:3-6`) | **No.** A VM's managed identity is not used. |
| `_VAULT` | `VAULT_ADDR` + `VAULT_TOKEN` | No |

`AZURE_CLIENT_SECRET` and `VAULT_TOKEN` are secrets. They belong in the unit's optional
`EnvironmentFile=-/etc/ferrum/ferrum-edge.secrets.env`, which the operator delivers with
mode 0600 and owner root (systemd reads it as root); this module never writes that file and refuses
those names in `env`.

For managed identity on Azure, use `terraform/modules/azure/edge-vmss-fleet` instead. It does not
use `_AZURE`: a boot-time helper (`ferrum-edge-azure-secrets`) reads Key Vault with the managed
identity through IMDS and hands Edge files through `_FILE` settings. See
`docs/providers/azure.md`.

TLS material for the HTTPS listener is best delivered with the `_SOURCE` settings, which take provider
URIs directly and support live reload (`docs/configuration.md`, TLS Material Sources), e.g.
`FERRUM_FRONTEND_TLS_CERT_SOURCE = "aws://ferrum/edge-tls#tls.crt"` in `env`.

### Caveats

- The user data (and therefore `resources_yaml`) is visible to anyone who can read instance
  attributes or the Terraform state, and to every process on the host through the metadata service.
- Changing any input changes the user data; fleet modules roll instances to apply it.
- Ansible (`ansible/roles/ferrum_edge`) and this module both write `/etc/ferrum/ferrum-edge.env`;
  use one installer per host. An in-place `ansible/playbooks/upgrade.yml` moves the host to the
  role: carry this module's inputs forward first (`ansible/README.md`, "Hosts installed by
  cloud-init"). The role keeps the `ferrum` account's IDs. This script creates the account with
  UID/GID 65532 when they are free (as the role, `vm/cloud-init` and the Edge image do) and with
  system IDs otherwise; an existing account keeps its IDs.
