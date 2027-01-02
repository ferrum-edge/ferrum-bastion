# Ferrum Bastion: Ansible bundle (VM target)

Deploys Ferrum Edge, Foundry and Nexus onto Linux hosts you already run, under systemd. The
bundle works without the Bastion CLI: write `inventory.yml` and `group_vars/all/bastion.yml` by
hand (examples in `inventories/examples/`), export the secrets, run the playbooks. The CLI writes
the same two files (render contract section 4) and runs the same playbooks.

Requirements: ansible-core 2.17 or later on the controller; targets with systemd, Python 3 and
sudo (Ubuntu 22.04/24.04, Debian 12, RHEL 9 family). The Edge release binary needs glibc 2.34 or later.
On Ubuntu and Debian hosts that run a container (Foundry, Nexus, `installMethod: container` Edge),
`ferrum_container_runtime` installs `python3-debian` from the distribution's apt repositories
before it adds Docker's repository; with `ferrum_container_runtime_install: false` it installs
nothing and the engine must already be there.

## Layout

| Path | Purpose |
|---|---|
| `ansible.cfg` | Inventory `inventory.yml`, roles from `roles/`, `become: true`, SSH pipelining |
| `playbooks/site.yml` | Converge: host prep, container runtime (where needed), Edge control planes, then gateways/data planes (both rolling: `serial`, default 1, health gate per host, `max_fail_percentage: 0`), Foundry, Nexus |
| `playbooks/verify.yml` | Read-only checks: units enabled and active, services running with what is installed, health endpoints, binary sha256, env file permissions, ownership record |
| `playbooks/upgrade.yml` | Ownership check, then rolling upgrade: CP one at a time, then gateways/DPs (`serial`, default 1), health gate per host, `max_fail_percentage: 0` |
| `playbooks/remove.yml` | Removes what Bastion installed; needs `-e bastion_remove_confirm=<environment>` |
| `playbooks/drift.yml` | `site.yml` in check mode; refuses to run without `--check` |
| `playbooks/identify.yml` | Read-only: reports each host's machine identity and the state of an installed Nexus key; the CLI runs it before it changes a host |
| `roles/ferrum_host` | Packages, time sync, kernel and file-descriptor tuning, `/etc/ferrum/bastion.json` |
| `roles/ferrum_container_runtime` | Docker CE from Docker's repositories (key fingerprint checked) or Podman |
| `roles/ferrum_edge` | Edge from the sha256-verified release binary (default) or the digest-pinned image |
| `roles/ferrum_foundry` | Foundry from its digest-pinned image (trusted-proxy auth by default) |
| `roles/ferrum_nexus` | One Nexus instance from a digest-pinned image you build (`scripts/build-nexus-image.sh`) |
| `inventories/examples/` | Static inventory, `group_vars` example, AWS/Azure/GCP dynamic inventory examples |

Each role documents its inputs in `meta/argument_specs.yml`; Ansible validates them when the role starts.

## Quick start (by hand)

```bash
cd ansible
cp inventories/examples/static.yml inventory.yml                       # edit hosts and groups
mkdir -p group_vars/all
cp inventories/examples/group_vars.all.bastion.yml group_vars/all/bastion.yml   # edit stack/environment

# Secrets: only through the controller environment (never in files of this bundle).
export BASTION_SECRET_EDGE_ADMIN_JWT="$(openssl rand -hex 32)"         # keep it: Foundry/Nexus need the same value
ansible-playbook playbooks/site.yml
ansible-playbook playbooks/verify.yml
ansible-playbook playbooks/drift.yml --check --diff                     # any "changed" task is drift
```

## Inventory groups

`ferrum_edge` holds every gateway host. cp-dp deployments put hosts into its children `ferrum_cp`
(`ferrum_edge_mode: cp`) and `ferrum_dp` (`ferrum_edge_mode: dp`, `ferrum_edge_cp_grpc_urls`);
`site.yml` refuses a host whose mode does not match its group. `ferrum_foundry` and `ferrum_nexus`
hold the Foundry and Nexus hosts (Nexus: exactly one host). Declare all five groups, even empty
ones, to avoid "Could not match supplied host pattern" warnings.

## Variables the CLI writes (`group_vars/all/bastion.yml`)

| Variable | Default | Meaning |
|---|---|---|
| `bastion_stack`, `bastion_environment` | required | Recorded in `/etc/ferrum/bastion.json`; `remove.yml` acts only on matching hosts |
| `bastion_target` | empty | Target name, recorded and compared like the stack and environment. By hand, set it when a host's record names a target |
| `ferrum_edge_version` | `1.7.0` | Edge release |
| `ferrum_edge_install_method` | `binary` | `binary` or `container` |
| `ferrum_edge_binary_url` | GitHub release | Asset URL, or a base URL ending in `/` (the role appends `ferrum-edge-linux-<arch>`) |
| `ferrum_edge_binary_sha256` | catalog values | `{x86_64: …, aarch64: …}`; the download is checked before it is installed |
| `ferrum_edge_image` | catalog digest | `repo@sha256:…` for the container method |
| `ferrum_edge_mode` | `file` | `file`, `database`, `cp` or `dp` (per host through group vars) |
| `ferrum_edge_namespace` | `ferrum` | `FERRUM_NAMESPACE` |
| `ferrum_edge_env` | `{}` | Further non-secret Edge settings (names from ferrum-edge `docs/configuration.md`) |
| `ferrum_edge_config_src` | empty document | File mode: resources document on the controller |
| `ferrum_edge_cp_grpc_urls` | — | dp hosts: `FERRUM_DP_CP_GRPC_URLS` |
| `ferrum_edge_dp_config_max_stale_seconds`, `ferrum_edge_dp_config_stale_action` | Edge defaults | dp hosts: `FERRUM_DP_CONFIG_MAX_STALE_SECONDS`, `FERRUM_DP_CONFIG_STALE_ACTION` (`fail_closed` or `readiness_only`); written to `group_vars/ferrum_dp/` from `products.edge.dataPlane` |
| `ferrum_foundry_image` | catalog digest | Foundry image |
| `ferrum_nexus_image` | — (required) | Nexus image; Nexus publishes none |
| `bastion_lock_digest` | — | Optional: recorded as `lockDigest` in `bastion.json` |
| `bastion_adopt_host` | `false` | Pass once as `-e bastion_adopt_host=true` to take over a host recorded for another stack or environment, or a host without a record that already holds a Ferrum installation (see Operations); the CLI never sets it |
| `bastion_adopt_legacy_target` | `false` | Pass once as `-e bastion_adopt_legacy_target=true` to accept a record of this stack and environment that names no target (see Operations). The CLI never sets it; it lists the hosts an earlier run of its own verified in `bastion_adopt_legacy_target_hosts` |

Role defaults (`roles/*/defaults/main.yml`) document everything else, for example
`ferrum_foundry_admin_url`, `ferrum_foundry_auth_mode`, `ferrum_nexus_public_url` (required),
`ferrum_nexus_db_driver`, `ferrum_host_hardening_enabled`.

`ferrum_foundry_admin_url` and `ferrum_nexus_admin_url` default to `http://127.0.0.1:9000`, the Edge admin
API on the same host, which Edge binds to loopback. Put `ferrum_foundry` and `ferrum_nexus` on hosts that also
run Edge (`ferrum_edge`, or `ferrum_cp` in cp-dp mode). The CLI enforces this for inline `vm.hosts`
(BST-3079) and renders no other admin URL; with your own inventory, set the admin URL yourself and expose
the Edge admin API to that host.

## Secrets

Secrets reach Ansible only as `BASTION_SECRET_<NAME>` in the controller environment, are read with
`lookup('ansible.builtin.env', …)` in `no_log` tasks and are written to
`/etc/ferrum/<service>.secrets.env` (mode 0600, owner and group root), the second
`EnvironmentFile` of each unit: systemd reads it as root, so no service account can. `site.yml` also
corrects the owner and mode of these files where an earlier version wrote them. Values never appear
in task output or `--diff`. Required secrets are checked by name before anything changes.

| `BASTION_SECRET_…` | Written as | Needed by |
|---|---|---|
| `EDGE_ADMIN_JWT` | Edge `FERRUM_ADMIN_JWT_SECRET`, Foundry `FERRUM_JWT_SECRET`, Nexus `FERRUM_ADMIN_JWT_SECRET` | Edge database/cp; Foundry; Nexus |
| `EDGE_DP_ADMIN_JWT` | Edge `FERRUM_ADMIN_JWT_SECRET` on data planes | Edge dp |
| `EDGE_DB_URL` | Edge `FERRUM_DB_URL` | Edge database/cp |
| `EDGE_CP_DP_JWT` | Edge `FERRUM_CP_DP_GRPC_JWT_SECRET` | Edge cp/dp |
| `EDGE_BASIC_AUTH_HMAC` | Edge `FERRUM_BASIC_AUTH_HMAC_SECRET` | optional (Nexus basic_auth APIs) |
| `EDGE_METRICS_BEARER` | Edge and Nexus `FERRUM_METRICS_BEARER_TOKEN` | optional |
| `FOUNDRY_TRUSTED_PROXY` | Foundry `FERRUM_TRUSTED_PROXY_SECRET` | Foundry trusted-proxy mode |
| `FOUNDRY_BFF_TOKEN` | Foundry `FERRUM_BFF_AUTH_TOKEN` | Foundry static mode (evaluation) |
| `NEXUS_SECRET_KEY` | Nexus `NEXUS_SECRET_KEY` | Nexus |
| `NEXUS_BOOTSTRAP_TOKEN` | Nexus `NEXUS_BOOTSTRAP_TOKEN` | optional (recommended) |
| `NEXUS_DB_URL` | Nexus `NEXUS_DB_URL` | Nexus with postgres/mysql/mongodb |
| `NEXUS_SMTP_PASSWORD` | Nexus `NEXUS_SMTP_PASSWORD` | optional |

Edge can read secrets through native references instead: set `ferrum_edge_secret_refs`, for
example `{FERRUM_DB_URL: {aws: "arn:aws:secretsmanager:…"}}`, which writes `FERRUM_DB_URL_AWS=…`
(suffixes `_VAULT`, `_AWS`, `_AZURE`, `_GCP`) and skips `BASTION_SECRET_EDGE_DB_URL`. Provider
credentials come from the instance identity or `ferrum_edge_env`. Foundry and Nexus read secrets
from the environment only (no `_FILE` or reference support upstream), so they need the admin JWT key
(and Nexus the metrics bearer token) as a value even when Edge gets a reference.

A secret that is unset on a later run is removed from the secrets file (the file is declarative).

Each Edge mode gets only the secrets it uses (`ferrum_edge_withheld_secrets_by_mode`). A data plane
(`ferrum_edge_mode: dp`) never receives the Edge database URL or the control plane's admin JWT keys:
the role leaves `FERRUM_DB_URL` and `FERRUM_ADMIN_JWT_VIEWER_SECRET` (values and native references)
out of its settings files and container environment, and takes its `FERRUM_ADMIN_JWT_SECRET`, which
Edge requires in dp mode, from `BASTION_SECRET_EDGE_DP_ADMIN_JWT` only (or, as a native reference,
from `ferrum_edge_dp_admin_jwt_ref`). Without one the role stops before it changes the host, and it
refuses one that equals `EDGE_ADMIN_JWT`, `EDGE_ADMIN_JWT_VIEWER` or `EDGE_CP_DP_JWT`. The CLI
resolves `BASTION_SECRET_EDGE_DB_URL`, `BASTION_SECRET_EDGE_ADMIN_JWT` and
`BASTION_SECRET_EDGE_ADMIN_JWT_VIEWER` only for targets that run a control plane, and
`BASTION_SECRET_EDGE_DP_ADMIN_JWT` only for those that run a data plane. A deployment removes values
an earlier version wrote. `site.yml` and `upgrade.yml` refuse a data-plane host that is also in
`ferrum_foundry` or `ferrum_nexus`, which need the control plane's admin key and admin API.

### Hosts installed by cloud-init

`upgrade.yml` (or `site.yml`) on a host that `terraform/modules/common/edge-cloud-init` installed
(the AWS, Azure and GCP fleet modules, `cloud-native/azure`) moves the host to this role: the role
rewrites `/etc/ferrum/ferrum-edge.env`, the secrets file and the unit from the inventory, and in
file mode serves `/etc/ferrum/resources.yaml` from `ferrum_edge_config_src` instead of the
module's `/etc/ferrum/config.yaml`. Carry the module's inputs forward before the first run: the
stack and environment names (`bastion_stack`, `bastion_environment`, recorded in
`/etc/ferrum/bastion.json`), `mode` and `namespace` (`ferrum_edge_mode`, `ferrum_edge_namespace`),
`env` and `enable_http3` (`ferrum_edge_env`, `FERRUM_ENABLE_HTTP3`), `secret_env` references
(`ferrum_edge_secret_refs`; the admin JWT reference of a dp host goes in
`ferrum_edge_dp_admin_jwt_ref`) and `resources_yaml` (`ferrum_edge_config_src`). The role also rewrites
`/etc/ferrum/ferrum-edge.secrets.env` from `BASTION_SECRET_*` only. The role cannot carry forward
two things, so replace (reimage) such hosts instead of upgrading them in place: provider credentials
you delivered in that file for the module (for example `VAULT_TOKEN` or `AZURE_CLIENT_SECRET` behind
`_VAULT`/`_AZURE` references), and the Azure scale set's Key Vault helper
(`terraform/modules/azure/edge-vmss-fleet` with `edge_secrets`), which hands Edge its secrets as
`_FILE` settings that the role's required-secret check does not accept. Compare the result with the
host's current `/etc/ferrum/ferrum-edge.env` and secrets file (names only) before running. The
`ferrum` account keeps the IDs cloud-init gave it (see Security notes). The role installs and
validates `/etc/ferrum/resources.yaml` before it rewrites the settings, the unit or the binary, so
a first run whose document fails validation (or is missing) leaves `FERRUM_FILE_CONFIG_PATH` on
`/etc/ferrum/config.yaml` and the host restarts as cloud-init left it; after a successful run,
`/etc/ferrum/config.yaml` is no longer read and can be deleted. After that, use one
installer per host: re-rendered user data no longer applies to it.

## Operations

- **Resources (file mode).** Change the document behind `ferrum_edge_config_src` and run
  `site.yml`. The candidate is checked with `ferrum-edge validate --mode file --spec` of the
  release the run installs (the sha256-verified binary staged in `ferrum_edge_download_dir`, root
  only, or the pinned image) before it replaces `/etc/ferrum/resources.yaml`, and before the
  binary, the unit or `ferrum-edge.env` change. The check runs on every run, on a private copy
  (with the document's extension, which selects Edge's parser), so a document the run does not
  replace, after a release change or already in place on the host, is checked too.
  `ferrum_edge_config_src` must name a file; a directory is refused. With the binary method the change is applied with SIGHUP
  (`systemctl reload`), without a restart. With the container method the service restarts
  (a brief interruption, Edge drains as on any restart): the container bind-mounts that single
  file, and the validated swap replaces it with a new file that a running container never sees,
  so a SIGHUP alone would keep serving the previous document. Every run also restarts a running
  container whose mounted document is not the live file (for example after an earlier run that
  only sent SIGHUP, or one interrupted before its handlers ran). `site.yml` restarts the
  container-method gateways one host at a time, each ready before the next, unless
  `-e bastion_deploy_serial` widens the batches (see below). An invalid document, or a
  missing `ferrum_edge_config_src`, fails the run and leaves the live file, the binary, the unit,
  the settings files and the running service untouched, so the service still restarts on its
  previous configuration. The staged binary runs from `ferrum_edge_download_dir`
  (`/var/cache/ferrum-bastion`): on a host that mounts it `noexec` the validation fails, before anything Edge runs from changes.
- **Settings and secrets.** A change to an env file, the binary or the unit restarts the service.
  A run can end after such a change and before the restart, or after it replaced the resources
  document and before the reload. So every run also restarts or reloads an Edge, Foundry or Nexus
  that does not run with what is installed, and `verify.yml` fails on it. It fails too when somebody
  changed the unit, an env file or the document by hand, also if they restarted the service: deploy
  again.
  The roles keep a record per service for this,
  `/etc/ferrum/.bastion-service-<edge|foundry|nexus>.json`. It names the running process and has a
  keyed digest of each file that the process has read, but no secret value, and only root can read it.
  The first run on a host writes the record and restarts nothing for it. If you delete it, the next
  run writes it again. A run that ends between the restart or reload and the update of the record costs
  one more restart or reload. A unit or drop-in with a new time and the same content costs one too.
  A run fails if, while it restarts or reloads the service, one of the files changes or another run gets
  ready to restart or reload it: the service may not have read what is installed. Deploy again.
  The time of a file decides only without a record (an earlier version's run was cut off, or the record
  was deleted), and when a file was changed and changed back and the service read it in between. Not
  noticed there: a file that was written within about a second of the start or reload, one that was
  put back with its old time (`cp -p`, `mv`) or that ansible-core before 2.17.5 replaced (it keeps the
  old time), and any file if the host's clock was changed since. The record shows that Edge got the
  signal to reload, not that it accepted the document.
  Edge drains for up to 110 s on SIGTERM (canonical unit `TimeoutStopSec`). `site.yml` (and so
  `ferrum-bastion deploy`) converges Edge control planes, then gateways and data planes, one host
  at a time: each host restarts and reports `/health` ready before the next starts, and the first
  failed host stops the run, so the hosts behind a load balancer never all restart together.
  `-e bastion_deploy_serial=25%` (or a number) widens the batches when running the playbook by hand.
- **Upgrade.** Change versions/digests, then `ansible-playbook playbooks/upgrade.yml`. Edge in
  database/cp mode runs forward-only migrations on start, and Nexus needs its own migrate command run
  while it is stopped ([upgrading](../docs/guides/upgrading.md)): stop Nexus, take the paired backup
  first and add `-e bastion_upgrade_backup_confirmed=true`. `-e bastion_upgrade_serial=25%` widens batches.
  Remove a host from its load balancer yourself if you need zero-error drains.
- **Ownership.** `site.yml` reads `/etc/ferrum/bastion.json` before it changes anything and
  refuses a host whose record names another stack, environment or target, or an ownership other than
  `managed`, instead of overwriting the record (which would also let this stack's `remove.yml`
  delete the other install). `upgrade.yml` and `remove.yml` require the record to match. To move a
  host to this stack deliberately, run `ansible-playbook playbooks/site.yml -e bastion_adopt_host=true`
  once from the bundle (the CLI does not pass this flag); the units of the other stack's install
  are then converged to this stack's settings.
  A record without a target (written before records named one, by hand without `bastion_target`, or
  by the standalone cloud-init user data)
  is refused too when `bastion_target` is set. Check that the host is this target's, then run
  `site.yml` once with `-e bastion_adopt_legacy_target=true`: unlike `bastion_adopt_host`, it still
  requires the same stack and environment. `upgrade.yml` and `remove.yml` accept such a record with the
  same flag, or for the hosts in `bastion_adopt_legacy_target_hosts`, which the CLI fills with hosts it
  verified before.
  A host **without** a record is also refused, before any change, when it already holds a Ferrum
  installation Bastion did not record: any entry in `/etc/ferrum`, a product role's configuration
  directory (`ferrum_edge_config_dir`, `ferrum_foundry_config_dir`, `ferrum_nexus_config_dir` as
  set in the inventory), `/var/lib/ferrum` or `/var/lib/ferrum-nexus` (`ferrum_host_install_dirs`);
  a file the product roles install or remove elsewhere (the Edge binary, the resources document,
  the download cache, the `ferrum-*.service` unit files: `ferrum_host_install_files`); a
  `ferrum-edge`, `ferrum-foundry` or `ferrum-nexus` unit that runs or is installed in any state,
  stopped or disabled included; or a `ferrum-foundry`/`ferrum-nexus` container. Recording such a
  host as `managed` would let a later `remove.yml` (with `bastion_remove_data=true` for data)
  delete files Bastion never owned. Empty directories pass. Data kept by this stack's own
  `remove.yml` carries a `.bastion-kept.json` marker naming the stack, environment and target and is
  taken back without the flag (the marker is deleted once the record is written); anything else,
  including a host built from the Packer image (its unit is installed and enabled), needs
  `-e bastion_adopt_host=true` once.
- **Remove.** `ansible-playbook playbooks/remove.yml -e bastion_remove_confirm=<environment>`.
  Hosts whose `/etc/ferrum/bastion.json` does not record this stack, environment and target as
  `managed` are refused (see Ownership for a record without a target). Data (`/var/lib/ferrum`,
  `/var/lib/ferrum-nexus`) is kept unless
  `-e bastion_remove_data=true`; kept data directories get a `.bastion-kept.json` marker so that
  this stack and environment can take them back (see Ownership), and the removal deletes the
  record. A later `remove.yml -e bastion_remove_data=true` (the CLI's `destroy --delete-data`
  after a `destroy` that kept data) deletes that data from a host without a record only when every
  data directory there carries this stack and environment's marker and nothing else of a Ferrum
  installation is on the host (the same check `site.yml` makes before it records a host); any
  other host without a record is refused before anything changes. Each data directory is deleted
  only when the record or its marker established it as this stack's. Without
  `bastion_remove_data=true`, or on a host where nothing of the stack is left, such a run changes
  nothing. Set `bastion_environment_protected: true` to also require
  `-e bastion_remove_protected=true`. Kernel settings stay in effect until reboot; images and the
  container runtime are kept.
- **Drift.** `ansible-playbook playbooks/drift.yml --check --diff` (same `BASTION_SECRET_*` as
  for `site.yml`, or the secrets file reports as drift).

## Security notes

- Edge runs as `ferrum` under the hardened canonical unit. The role creates that account with
  UID/GID 65532 (`ferrum_edge_uid`/`ferrum_edge_gid`, the image's runtime UID). An existing `ferrum`
  account keeps its IDs: another installer may have created it (the `edge-cloud-init` module
  allocates system IDs when 65532 is taken), and renumbering a running service's account fails
  half way and leaves files the next start cannot read. Foundry and Nexus likewise keep an existing
  `ferrum` group's GID. The container method runs Edge as `ferrum_edge_uid:ferrum_edge_gid`, so it
  refuses an existing account with other IDs before changing anything; set both to that account's
  IDs, or migrate the account yourself with Edge stopped.
- Foundry runs as `ferrum-foundry` (UID/GID 65530, `ferrum_foundry_uid` /
  `ferrum_foundry_gid_runtime`), a system account without a login shell that the role creates and
  that owns no file on the host, instead of the image's own UID 65532 (the `ferrum` account Edge runs
  as). The role refuses IDs another account or group already holds, and an existing `ferrum-foundry`
  account or group with other IDs. `remove.yml` removes the account and group.
- Nexus runs as `ferrum-nexus` (UID/GID 65531, `ferrum_nexus_uid` / `ferrum_nexus_gid_runtime`), a
  system account without a login shell that the role creates and that owns `ferrum_nexus_data_dir`
  (mode 0750) and so the SQLite database. The role refuses IDs another account or group already
  holds, and an existing `ferrum-nexus` account or group with other IDs (it never renumbers one).
  An inventory that pins `ferrum_nexus_uid: 1000` (the image's former runtime UID) is refused where
  a login account holds that UID: drop the override or choose unused IDs. The account and group are
  created early in the role, before its `NEXUS_SECRET_KEY` checks; a deploy those checks refuse
  keeps them (and the `ferrum` group, the configuration directory and the data directory's identity
  record), and leaves a running Nexus, its settings files and its data as they were.
- **Upgrading a host where Nexus ran as UID 1000.** The first run after the upgrade moves the data
  directory an earlier version created for UID 1000 to `ferrum-nexus`, and Nexus is down while it
  does: from the stop of its unit and container until the new unit starts it at the end of the
  role. Before stopping anything the role walks the directory read-only and refuses (Nexus keeps
  running) a mount below it, a file of the old owner with more than one hard link, a subdirectory
  that is neither the old owner's nor root's (or root's but writable by others or with an ACL), a
  container runtime it cannot reach in the unit's clean environment, and processes whose open
  files it cannot inspect. With Nexus stopped it refuses a container that still runs and a
  process of another account (not root) that has a file below the directory open; those messages
  say that Nexus is stopped and how to start it again. The move itself changes ownership without
  following links (each directory is opened relative to its parent, and changes owner before it is
  read), stays on the data directory's filesystem, gives only the old owner's entries to
  `ferrum-nexus` (root's `.bastion-id` and key marker stay root's), removes POSIX ACLs from the
  directory and every moved entry, and clears their group and other write bits. While it runs the
  directory belongs to root (mode 0700), holding root's record of the move
  (`.bastion-nexus-owner-move.json`), and it gets `ferrum-nexus` last. A move that is interrupted,
  or refused after it has started, therefore leaves a directory only root can enter, and the next
  run finishes it (with the same `ferrum_nexus_uid` and `ferrum_nexus_gid_runtime`: the role refuses
  to finish it with other IDs). Until then Nexus stays stopped, and its old unit, still enabled,
  cannot use the moved files, so a reboot in between leaves it failing to start. The same holds
  when the run fails after the move but before the new unit is installed. A refusal with Nexus
  stopped but before the move starts changes nothing else: the old unit stays enabled, so a reboot
  or `systemctl start ferrum-nexus.service` starts Nexus as it was.
  To resolve a hard-link refusal, find the file's other names on its own filesystem
  (`find "$(findmnt -n -o TARGET -T FILE)" -xdev -samefile FILE`) and remove those outside the data
  directory, and any second name inside it; Nexus's files need only one name. Descriptors a
  process opened before the move keep the access they had; the role refuses such processes while
  it can see them, and a reboot after the upgrade ends any it cannot. Change
  `ferrum_nexus_container_name` or `ferrum_nexus_container_runtime` in a later run, not in the run
  that moves the directory: the role stops the old unit but checks only the configured container.
  `bastion_remove_data=true` removes the account and group only when they carry these IDs.
- Foundry binds `127.0.0.1:8080` and Nexus `127.0.0.1:8787` by default; publish them through an
  identity-aware TLS proxy (Foundry trusted-proxy mode needs one: for example the upstream
  oauth2-proxy + nginx starter). The roles do not install that proxy.
- Foundry's `FERRUM_ADMIN_URL` must be `https` unless Edge is on the same host (loopback).
- Downloads are checked before use: the Edge binary by sha256, Docker's repository key by fingerprint.
- On SELinux hosts (`ansible_facts.selinux.status == "enabled"`, enforcing or permissive), Nexus
  mounts `ferrum_nexus_data_dir` with a private container label (`Z`); Podman or Docker relabels it
  recursively to `container_file_t` on every container start, so point it at a directory used only
  by Nexus. `site.yml` and `upgrade.yml` (in their preflight plays, before any product changes) and
  the role refuse a data directory named with characters other than letters, digits and `._/-`, one
  with another filesystem mounted inside it, and one that overlaps an Edge state directory either
  way (`ferrum_edge_state_dir`, the one recorded in `/etc/ferrum/bastion.json` or named by an
  installed `ferrum-edge.service`; compared after resolving symlinks, by path inside the filesystem
  per the mount table (the visible mount, and binds inside the Edge directory), and by device and
  inode, so bind mounts count), and a `ferrum_host_dir_id_file` that is not a plain file name, before
  `ferrum_host` writes it; `ferrum_host` already refuses a symlinked data directory. The unit also refuses
  to start (`ExecStartPre`) unless the data directory still resolves to the path the role checked
  and holds the identity file (`ferrum_host_dir_id_file`, `.bastion-id` by default) recorded for it
  in `bastion.json` (compared by SHA-256; another filesystem mounted there, or a data volume that
  did not mount, is refused), and while a filesystem is mounted inside it. Controller checks:
  `tests/integration/ansible/nexus-selinux-mounts.yml` and `nexus-selinux-paths.yml`; a deploy with
  Podman on AlmaLinux 9 (enforcing) was run by hand, not in CI.

## Not covered or not proven

See `tests/integration/ansible/README.md` for what the integration test proves. In short: the
binary method in file mode on Ubuntu 24.04 is converge-tested. The cp and dp modes (binary method, plaintext CP/DP
gRPC), Foundry and Nexus on Docker, and three upgrades between versions ran by hand through the CLI, over SSH on two systemd
containers ([to 1.5.0](../docs/qualification/2026-12-29-suite-upgrade.md), [to
1.6.0](../docs/qualification/2026-12-30-suite-upgrade.md), [to
1.7.0](../docs/qualification/2027-01-01-suite-upgrade.md)), not in CI. A second test converges Edge's container method
in database mode, Foundry and Nexus on a GitHub-hosted runner (CI job `ansible-containers`, first run
[2027-01-01](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/53193436430)). RHEL and the dynamic
inventory examples are lint- and syntax-checked only.

On SELinux hosts (`ansible_facts.selinux.status == "enabled"`, enforcing or permissive), the Edge
container method mounts the validation candidate, `ferrum_edge_resources_path` and
`ferrum_edge_state_dir` with a private container label (`Z`); Podman or Docker relabels those
paths to `container_file_t` on every container start, so point both variables at paths used only
by Edge. Ansible detects SELinux through `libselinux` itself; `python3-libselinux` is not needed
(checked on AlmaLinux 9 without it). The role refuses, before it creates the state directory or
installs the unit, a state directory that is a symlink, is named with characters other than
letters, digits and `._/-`, has another filesystem mounted inside it, or overlaps a Nexus data
directory (configured, recorded in `bastion.json` or mounted by an installed
`ferrum-nexus.service`; compared through symlinks, bind mounts and overmounts; the configured one
on Nexus hosts, or where it holds kept or bound Bastion data), a resources path that names a
directory, the state directory or its identity file, lies in a Nexus data directory, or is named
(where configured or where it resolves) with characters other than letters, digits and `._/-`,
and a `ferrum_host_dir_id_file` that is not a plain file name; `site.yml` and `upgrade.yml` run the
same check in their preflight plays, before any product changes. The unit also refuses to start
(`ExecStartPre` checks) unless the state directory still resolves to the checked path and holds the
`.bastion-id` recorded for Edge, while a filesystem is mounted inside it, or unless the resources
document is a regular file (not a symlink) that resolves where the role checked it. The controller checks are
`tests/integration/ansible/selinux-mounts.yml` and `selinux-paths.yml`; a file-mode deploy with
Podman on AlmaLinux 9 (enforcing) was run by hand, not in CI.
