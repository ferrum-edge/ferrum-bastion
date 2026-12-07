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
   | `/etc/sysctl.d/90-ferrum-edge.conf` | `0644` | `docs/infrastructure_sizing.md` OS-level tuning (+ reserved listener ports) |
   | `/usr/local/sbin/ferrum-edge-install` | `0700` | install script (`templates/ferrum-edge-install.sh.tftpl`) |
2. `runcmd` runs the install script, which fails the boot step (non-zero) on any error:
   - refuses unknown architectures and glibc older than 2.34 (release binaries are glibc-only);
   - creates the `ferrum` system group/user (no login shell);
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

### Plan-time refusals (fail closed)

- `env` must not contain secret base names (`FERRUM_ADMIN_JWT_SECRET`, `FERRUM_DB_URL`,
  `FERRUM_CP_DP_GRPC_JWT_SECRET`, `FERRUM_BASIC_AUTH_HMAC_SECRET`, `FERRUM_METRICS_BEARER_TOKEN`,
  `FERRUM_PLUGIN_SECRET_*`, …): user data and Terraform state are not secret stores (ADR-0006).
- `env`/`secret_env` must not set `FERRUM_MODE`, `FERRUM_NAMESPACE`, `FERRUM_ENABLE_HTTP3`,
  `FERRUM_FILE_CONFIG_PATH`.
- A base variable plus a suffixed source (or two suffixes) for the same key is refused — Edge would
  refuse to start with "Multiple secret sources" (`docs/cli.md`, External secret resolution).
- `secret_env` values must match the documented reference format per suffix
  (`FEATURES.md`, Secrets Management → Backend Authentication):
  `_AWS` `<secret-name-or-arn>[#<json_key>]`, `_AZURE` `https://<vault>.vault.azure.net/secrets/<name>[/<version>]`,
  `_GCP` `projects/<p>/secrets/<s>/versions/<v>`, `_VAULT` `<mount>/data/<path>[#<key>]`.

### Secret references, not values

Native-suffix references go into `ferrum-edge.env` because they are references; Edge resolves them at
startup with the host's cloud identity (instance profile, managed identity, service account) and
removes the suffixed variables from its environment afterwards (`FEATURES.md`). The unit's optional
`EnvironmentFile=-/etc/ferrum/ferrum-edge.secrets.env` stays available for operators who must
deliver a value another way (for example `VAULT_TOKEN`); this module never writes it.

TLS material for the 8443 listener is best delivered with the `_SOURCE` settings, which take provider
URIs directly and support live reload (`docs/configuration.md`, TLS Material Sources), e.g.
`FERRUM_FRONTEND_TLS_CERT_SOURCE = "aws://ferrum/edge-tls#tls.crt"` in `env`.

### Caveats

- The user data (and therefore `resources_yaml`) is visible to anyone who can read instance
  attributes or the Terraform state, and to every process on the host through the metadata service.
- Changing any input changes the user data; fleet modules roll instances to apply it.
- Ansible (`ansible/roles/ferrum_edge`) and this module both write `/etc/ferrum/ferrum-edge.env`;
  use one installer per host.
