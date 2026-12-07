# Ansible bundle integration test

```bash
tests/integration/ansible/run.sh                # static checks + real converge (Docker, network)
tests/integration/ansible/run.sh --static-only  # static checks and the existing-install check (no Docker target)
```

Needs Docker, Python 3, ansible-core 2.17+, ansible-lint, yamllint and the `community.docker`
collection (set `BASTION_IT_COLLECTIONS_PATH` if it is not on Ansible's default path). The
converge downloads the Edge release binary from GitHub. Output: `.work/evidence/RESULTS.md` and
redacted playbook logs (CI uploads `.work/evidence/`). The test container and the test image tag
are removed at the end; `BASTION_IT_KEEP_IMAGE=1` keeps the image for faster reruns.

## What it does

The target is `Dockerfile.ubuntu2404-systemd`: Ubuntu 24.04 (pinned by digest) with systemd as
PID 1, run as a privileged container and reached with the `community.docker.docker` connection.
It stands in for a VM; the playbooks run unchanged from `ansible/`.

1. `yamllint` (ansible/, vm/, this directory), `ansible-lint --offline --strict --profile production`
   in `ansible/`, `ansible-playbook --syntax-check` of all five playbooks. Then
   `existing-install.yml` runs `ferrum_host`'s check for a host without an ownership record on the
   controller, against fixture directories and fixture unit states (no target, no Docker): empty
   directories pass; a configuration file (also in a custom `ferrum_edge_config_dir`), a data file
   or the Edge binary is refused with a message naming it and `bastion_adopt_host`; so is a
   `ferrum-*` unit that runs or is installed (stopped and enabled, or disabled), while a unit
   systemd reports as not-found passes; `-e bastion_adopt_host=true` passes; data marked as kept by
   this stack passes, and data marked for another stack is refused.
2. `site.yml` (file mode, binary method, `BASTION_SECRET_EDGE_ADMIN_JWT` and
   `BASTION_SECRET_EDGE_METRICS_BEARER` exported): `ferrum-edge.service` active, `/health` on
   `127.0.0.1:9000` reports ready, installed binary sha256 equals `catalog/products/edge.yaml`,
   installed unit byte-identical to `vm/systemd/ferrum-edge.service`, env files 0640 root:ferrum,
   `/etc/ferrum/bastion.json` correct.
3. Second `site.yml`: `changed=0`. Then `/etc/ferrum/bastion.json` is edited to name another stack:
   `site.yml` refuses the host before any change (`changed=0`, record kept), `remove.yml` with
   confirmation refuses it too, and `site.yml -e bastion_adopt_host=true` takes it over (record
   rewritten to this stack).
4. `verify.yml`: `changed=0`. `drift.yml --check --diff`: `changed=0`; without `--check` it refuses
   before any host play.
5. Drift: an env file edited on the host is reported by `drift.yml` (host untouched) and repaired
   by `site.yml`.
6. Resources: a document with a broken integrity seal is refused by `ferrum-edge validate` and the
   live file stays; a valid document is installed and applied by SIGHUP (same PID; the new route
   answers 502 from a closed backend instead of 404).
7. `upgrade.yml` at the same version: health-gated, `changed=0`.
8. `remove.yml` without confirmation refuses before any removal play; with
   `-e bastion_remove_confirm=ansible` it removes binary, unit, env files, resources, tuning files,
   download cache and the ownership record and keeps `/var/lib/ferrum`, marked with
   `.bastion-kept.json` for this stack. A standalone `/etc/ferrum/ferrum-edge.env` is then written:
   `site.yml` refuses the host without a record (`changed=0`, no record written). Without it,
   `site.yml` takes the kept data back (marker removed, host recorded), and `remove.yml` runs again.
9. `vm/cloud-init/ferrum-edge.yaml`: `cloud-init schema` (Ubuntu 24.04 cloud-init, unprivileged
   container), then its `packages`, `write_files` and `runcmd` applied by `cloud-init-apply.yml`: download and
   sha256 check, unit active, `/health` 200.

Every playbook log is checked for the exported secret values (the run fails if one appears).

## What is proven, and what is not

Proven by this test (latest results in `.work/evidence/RESULTS.md`; last recorded run:
2026-12-07T01:52:04Z, PASS, Docker 29.5.2 on linux/arm64, ansible-core 2.22.1, ansible-lint 26.11.1):

- `ferrum_host` and `ferrum_edge` (binary method, file mode) on Ubuntu 24.04 arm64: converge,
  idempotency, verify, drift detection, validated resources swap with SIGHUP reload, upgrade
  no-op with health gate, confirmed removal.
- Host ownership: a host whose `/etc/ferrum/bastion.json` names another stack is refused by
  `site.yml` (record kept, nothing changed) and by `remove.yml`; `-e bastion_adopt_host=true` takes
  it over and rewrites the record.
- Secret handling: values only from `BASTION_SECRET_*`, written 0640 root:ferrum, absent from output.
- The standalone cloud-init user data installs and starts Edge (applied by a harness, see below).

Not proven (lint, argument specs and syntax-check only):

- Added after the last recorded run, not yet run in the container: the refusal of a host without a
  record that holds an unrecorded install, and the take-back of this stack's kept data (step 8).
  The controller-only existing-install scenarios of step 1 have run and pass.
- `ferrum_edge` container method, `ferrum_container_runtime`, `ferrum_foundry`, `ferrum_nexus`
  (Docker-in-Docker inside the systemd container was not attempted).
- Edge database, cp and dp modes; `ferrum_edge_secret_refs` (native references); x86_64; Debian,
  RHEL; real SSH targets; multi-host serial upgrades; the AWS/Azure/GCP dynamic inventory examples.
- A real cloud-init boot: cloud-init itself is not run in the privileged container because its
  datasource probe reads the Docker host VM's own seed disk; the harness applies `packages`,
  `write_files` and `runcmd` the way cloud-init does.
- `vm/packer/ferrum-edge.pkr.hcl`: Packer was not available; never validated or built.
- A container is not a VM: kernel tuning (`sysctl`) partly applies inside the container's
  namespaces only, and time synchronisation is enabled but not started there.
