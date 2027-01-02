# Ansible bundle integration tests

Two tests. `run.sh` converges the Edge binary method into a systemd container and covers most of this
page. [`containers.sh`](#the-container-services-containerssh) converges Foundry, Nexus and the Edge
container method on a GitHub-hosted runner, in CI only.

```bash
tests/integration/ansible/run.sh                # static checks + real converge (Docker, network)
tests/integration/ansible/run.sh --static-only  # static checks and the existing-install and remove checks (no Docker target)
```

Needs Docker, Python 3, ansible-core 2.17+, ansible-lint, yamllint and the `community.docker`
collection (set `BASTION_IT_COLLECTIONS_PATH` if it is not on Ansible's default path). The path
of the checkout must not contain a space. The converge downloads the Edge release binary from GitHub.
Output: `.work/evidence/RESULTS.md` and redacted playbook logs (CI uploads `.work/evidence/`). The
test container and the test image tag are removed at the end; `BASTION_IT_KEEP_IMAGE=1` keeps the
image for faster reruns.

## What it does

The target is `Dockerfile.ubuntu2404-systemd`: Ubuntu 24.04 (pinned by digest) with systemd as
PID 1, run as a privileged container and reached with the `community.docker.docker` connection.
It stands in for a VM; the playbooks run unchanged from `ansible/`.

1. `yamllint` (ansible/, vm/, this directory), `ansible-lint --offline --strict --profile production`
   in `ansible/`, `ansible-playbook --syntax-check` of every playbook in `ansible/playbooks/`. Then
   `existing-install.yml` runs `ferrum_host`'s check for a host without an ownership record on the
   controller, against fixture directories and fixture unit states (no target, no Docker): empty
   directories pass; a configuration file (also in a custom `ferrum_edge_config_dir`), a data file
   or the Edge binary is refused with a message naming it and `bastion_adopt_host`; so is a
   `ferrum-*` unit that runs or is installed (stopped and enabled, or disabled), while a unit
   systemd reports as not-found passes; `-e bastion_adopt_host=true` passes; data marked as kept by
   this stack passes, and data marked for another stack is refused. `remove-check.yml` runs the
   removal check of `remove.yml` (`ferrum_host`'s `verify_remove.yml`) the same way: a host recorded
   for this stack may delete every data directory, one recorded for another stack is refused; on a
   host without a record, removal goes on only when every data directory there carries this
   stack's kept-data marker (one or both directories), and is refused for an unmarked directory
   beside a marked one, another stack's marker, a marker not written by Bastion, unmarked data, and
   kept data beside the Edge binary or a `ferrum-*` unit; without `bastion_remove_data`, or with
   nothing left, there is nothing to do. `selinux-mounts.yml` renders `ferrum_edge`'s container
   validation command and unit for five SELinux fact shapes: enforcing and permissive hosts mount
   the validation candidate, the resources document and the state directory with a private label
   (`Z`) and nothing else, and the labeled unit is the unlabeled one plus its `ExecStartPre`
   checks; disabled, library-less and fact-less hosts keep the unlabeled mounts and no SELinux
   lines. `run.sh` executes the rendered start-time checks: the state directory's resolution and
   recorded `.bastion-id` (unchanged, symlinked parent, other, missing, whitespace-padded,
   trailing-garbage, custom-named and symlinked identity file, redirected parent), nested mounts
   against fixture mount tables, and the resources document (regular, symlinked, directory,
   missing, symlinked parent unchanged and redirected). `selinux-paths.yml` runs the role's check before that relabeling against fixture
   paths, a fixture ownership record, a fixture Nexus unit and a fixture mount table: a symlinked
   state directory, the root, one whose name needs escaping or ends in a newline, a mount nested in
   it, an identity file name that is not a plain name, a resources path at the state directory or
   its identity file, resolving to a name that needs escaping, or that is a directory
   (trailing slash, directory, symlink to one) or lies in a Nexus data directory (directly, bound
   into one, or a symlink where it stands or to a file there), and an overlap with a Nexus data
   directory are refused, whether that directory is configured on a Nexus host (or holds kept or
   bound Bastion data on an Edge-only host), recorded in
   `bastion.json` or mounted by `ferrum-nexus.service` (commented lines ignored), and whether the overlap is by path,
   through a symlinked parent, a bind of either directory into or onto the other, or an
   overmount; an unreadable record stops the check. A fresh host, an existing document, a volume
   mounted at the state directory itself, sibling Nexus directories, Nexus configured only for
   other hosts (also at a path holding Edge's own recorded identity), other bind mounts and
   overmounts, and non-file modes pass. `account-ids.yml` runs `ferrum_edge`'s service account
   ID resolution against a fixture `getent` (issue #31): a new account gets `ferrum_edge_uid`/`gid`,
   an existing account (or only its group) keeps its IDs even when they are set, a user whose
   primary group is not the `ferrum` group is refused, and the container method refuses an existing
   account with other IDs unless they are set to match.
2. `site.yml` (file mode, binary method, `BASTION_SECRET_EDGE_ADMIN_JWT` and
   `BASTION_SECRET_EDGE_METRICS_BEARER` exported): `ferrum-edge.service` active, `/health` on
   `127.0.0.1:9000` reports ready, installed binary sha256 equals `catalog/products/edge.yaml`,
   installed unit byte-identical to `vm/systemd/ferrum-edge.service`, settings file 0640
   root:ferrum and secret settings file 0600 root:root (the `ferrum` account cannot read it),
   `/etc/ferrum/bastion.json` correct. Before this, the pinned Foundry image is started with the
   `ferrum_foundry` role's UID/GID and container restrictions and must become healthy.
3. Second `site.yml`: `changed=0`. Secret settings files made group-readable by hand, also those of
   products the host does not list, are corrected by the next `site.yml`. Then `/etc/ferrum/bastion.json` is edited to name another stack:
   `site.yml` refuses the host before any change (`changed=0`, record kept), `remove.yml` with
   confirmation refuses it too, and `site.yml -e bastion_adopt_host=true` takes it over (record
   rewritten to this stack).
4. `verify.yml`: `changed=0`. `drift.yml --check --diff`: `changed=0`; without `--check` it refuses
   before any host play.
5. Drift: an env file edited on the host is reported by `drift.yml` (host untouched) and repaired
   by `site.yml`. Then Edge is left as by a run that ended before the restart or the reload: the
   installed files are right, and the process still has something older. What is checked:

   | Edge still has the previous | `verify.yml` refuses it | `drift.yml` reports it | `site.yml` repairs it |
   |---|---|---|---|
   | binary | yes | not run | restart |
   | settings | not run | not run | restart |
   | settings, with an old time on the file | yes | yes, Edge left alone | restart |
   | resources document | yes | yes, Edge left alone | reload, same PID |
   | resources document, without a service record | yes | not run | not run |

   The next `site.yml` is `changed=0`; for the first two rows that is checked once, after both.
   An Edge that somebody restarted, or whose service record was deleted, is not restarted or reloaded
   (`verify.yml` passes, `site.yml` is `changed=0`). A `site.yml` during which the document is replaced
   after Edge has read it fails, `verify.yml` refuses that Edge, and the next `site.yml` reloads it.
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
   Then the kept data is deleted by a later `remove.yml -e bastion_remove_data=true` (the CLI's
   `destroy --delete-data` after a destroy that kept data) although the record is gone: with the
   marker rewritten to another stack it is refused before any removal play and the data stays;
   without `bastion_remove_data` a run changes nothing; with it `/var/lib/ferrum` and the `ferrum`
   user are gone, and a repeated run changes nothing.
   Then a `ferrum` account created as the `edge-cloud-init` installer does when 65532 is taken
   (system IDs): `site.yml` and `upgrade.yml` (Edge running) keep its IDs, files carry its group,
   both refuse the container method on it in their preflight (record, account and Edge untouched),
   and Edge restarts and serves its route. Then the host is made to look like one the
   `edge-cloud-init` module installed in file mode (issue #94): Edge serves `/etc/ferrum/config.yaml`
   and `/etc/ferrum/resources.yaml` does not exist. `upgrade.yml` with a document `ferrum-edge
   validate` refuses, with a missing `ferrum_edge_config_src`, and with that invalid document
   already in place at `/etc/ferrum/resources.yaml` (the install would change nothing), stops at the
   validation of a private copy of the candidate (removed afterwards), at the resources document
   before the binary, the unit or the settings files are written (their sha256 unchanged, no
   `resources.yaml`), and Edge restarts on its previous configuration and serves its route; with a
   valid document it repoints `FERRUM_FILE_CONFIG_PATH` to `/etc/ferrum/resources.yaml` and Edge
   restarts on it. `remove.yml -e bastion_remove_data=true` clears the host.
9. `vm/cloud-init/ferrum-edge.yaml`: `cloud-init schema` (Ubuntu 24.04 cloud-init, unprivileged
   container), then its `packages`, `write_files` and `runcmd` applied by `cloud-init-apply.yml`: download and
   sha256 check, unit active, `/health` 200.

Every playbook log is checked for the exported secret values (the run fails if one appears).

The static part also runs two `ferrum_nexus` checks on the controller. `nexus-selinux-mounts.yml`
renders the Nexus unit for five SELinux fact shapes. Enforcing and permissive hosts mount the data
directory with a private label (`Z`) and refuse, at every start (`ExecStartPre`), unless the data
directory still resolves to the path the role checked and holds the recorded `.bastion-id`, and
while a filesystem is mounted inside it; apart from those lines and the label, the unit is the
unlabeled one. Disabled, library-less and fact-less hosts render the same unit as before, without
SELinux lines, and `ferrum_host`'s provenance task still reads the data directory from the labeled
unit. `run.sh` executes both rendered start-time checks against fixture paths and mount tables
(unchanged, symlinked and redirected parent; another, missing, whitespace-padded, trailing-garbage,
custom-named and symlinked identity file; plain, volume, sibling, nested and escaped mounts).
`nexus-selinux-paths.yml` runs the role's check before that relabeling (also run by the `site.yml`
and `upgrade.yml` preflights) against fixture paths, a fixture mount table, a fixture ownership
record and a fixture Edge unit: a symlinked data directory, one whose name needs escaping or ends in
a newline, a mount nested in it, an identity file name that is not a plain name, and an overlap with
an Edge state directory (either way, through a
symlinked parent or a symlinked Edge directory, through a bind mount of an Edge subdirectory (also
one hiding a volume) or of the data directory, a bind of part of the data directory inside Edge,
recorded in `bastion.json` or used by an installed Edge unit) are refused; a fresh host, an existing
directory, a volume mounted at the data directory, an unrelated directory bound there or inside
Edge, a prefix-sibling Edge directory, a recorded Edge directory beside it and a custom identity
file name pass. Real bind mounts
were checked on a VM (they need root), the fixture mount table stands in for them here.

## The container services: `containers.sh`

`make test-ansible-containers`, CI job `ansible-containers`. The target is the machine the test runs on, a
GitHub-hosted Ubuntu 24.04 runner with its own systemd and Docker, reached with `ansible_connection: local`.
**It installs Edge, Foundry and Nexus there.** So it refuses to run, before it changes anything, unless
`GITHUB_ACTIONS` is `true` and `RUNNER_ENVIRONMENT` is `github-hosted`. Do not set these on a machine you
want to keep.

Edge runs in database mode, with PostgreSQL in a container beside it, because Nexus writes to Edge's admin
API. Edge and Foundry come from the images the current suite pins. Nexus is built from the pinned commit
(`scripts/build-nexus-image.sh --push`) into a registry container on loopback, and the role pulls it from
there. All secrets are random and made for the run. The playbooks run unchanged, with two settings for the
runner: it keeps its own Docker (`ferrum_container_runtime_install: false`) and time synchronization
(`ferrum_host_time_sync: false`).

1. First `site.yml`: the three services are enabled and healthy on the pinned images, and Nexus reaches
   Edge. `verify.yml` and a second `site.yml`: `changed=0`.
2. For each product, **earlier settings**: the inventory gets another value of one setting, and a `site.yml`
   ends between the installation and the restart (systemd refuses the restart). The new value is in the env
   file, and the same process and container go on with the old one. `verify.yml` must fail on this product and
   name the env file. The next `site.yml` must restart it for the same reason, with no installed file written
   and the other two services left alone, and `verify.yml` must pass again.
3. For each product, **an earlier image**: `site.yml` moves the three services to another image (the pinned
   one with a label added, so the program is the same). Then the inventory names the pinned image again, and
   `site.yml` ends before the restart as in step 2. `verify.yml` must fail and name the image. Then the
   container ends, and systemd, which still has the earlier unit loaded, starts the earlier image again, so
   that the process is newer than every installed file. `verify.yml` must fail again, and `site.yml` must
   repair it as in step 2.
4. `site.yml`: `changed=0`.
5. `remove.yml` with `bastion_remove_data=true`: units, processes, containers, settings, data directories and
   the ownership record are gone.

Results: `.work/containers/evidence/` has `RESULTS.md` and the redacted logs, in CI the artifact
`ansible-containers-evidence`. A secret value in Ansible's output fails the run.

Not proven by this test: an installation of Docker by `ferrum_container_runtime`, Podman, an upgrade between
releases, Edge's file mode with the container method, and a target reached over SSH.

First CI run: [2027-01-01](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/53193436430), with suite
2027.01.0. Before it, the test passed on 2027-01-01 in a stand-in for the runner: a privileged Ubuntu 24.04 container
with systemd and its own Docker, once 28.0.4 (the version on the runner image) and once 29.10.2 (linux/arm64,
ansible-core 2.22.1).

## What is proven, and what is not

This section is about `run.sh`. Proven by it (latest results in `.work/evidence/RESULTS.md`; last recorded run:
2027-01-02T00:45:35Z with Edge 1.7.0, PASS, 68 steps, Docker 29.5.2 on linux/arm64, ansible-core 2.22.1,
ansible-lint 26.11.1):

- `ferrum_host` and `ferrum_edge` (binary method, file mode) on Ubuntu 24.04 arm64: converge,
  idempotency, verify, drift detection, restart or reload of an Edge that a cut-off run left on the
  previous files, validated resources swap with SIGHUP reload, upgrade no-op with health gate,
  confirmed removal.
- Host ownership: a host whose `/etc/ferrum/bastion.json` names another stack is refused by
  `site.yml` (record kept, nothing changed) and by `remove.yml`; `-e bastion_adopt_host=true` takes
  it over and rewrites the record. A host without a record that holds an unrecorded install is
  refused by `site.yml` (`changed=0`, no record written); data kept by this stack's removal is
  taken back by `site.yml` and deleted by a later `remove.yml -e bastion_remove_data=true` through
  its marker, and another stack's marker is refused (step 8; the controller scenarios of step 1).
- Secret handling: values only from `BASTION_SECRET_*`, written 0600 root:root, absent from output.
- A first run on a host the `edge-cloud-init` module installed in file mode (simulated: its paths
  and settings, not its user data) leaves the host restartable on its previous configuration when
  the resources document is invalid or missing (step 8).
- The standalone cloud-init user data installs and starts Edge (applied by a harness, see below).

Not proven by this test (lint, argument specs and syntax-check only, unless stated; the cp and dp modes, Foundry
and Nexus also ran by hand in the
[suite-upgrade rehearsal](../../../docs/qualification/2027-01-01-suite-upgrade.md)):

- A converge with the `ferrum_edge` container method, `ferrum_foundry` or `ferrum_nexus`
  ([`containers.sh`](#the-container-services-containerssh) does that), and an installation by
  `ferrum_container_runtime`, which neither test covers. In the systemd container, `site.yml` with Foundry or
  Nexus ran only up to a refusal (for example of a missing secret), and `ferrum_container_runtime` only with a
  stand-in Podman and installation turned off.
- Edge database, cp and dp modes; `ferrum_edge_secret_refs` (native references); x86_64; Debian,
  RHEL; real SSH targets; multi-host serial upgrades; the AWS/Azure/GCP dynamic inventory examples.
- A real cloud-init boot: cloud-init itself is not run in the privileged container because its
  datasource probe reads the Docker host VM's own seed disk; the harness applies `packages`,
  `write_files` and `runcmd` the way cloud-init does.
- `vm/packer/ferrum-edge.pkr.hcl`: Packer was not available; never validated or built.
- A container is not a VM: kernel tuning (`sysctl`) partly applies inside the container's
  namespaces only, and time synchronisation is enabled but not started there.
