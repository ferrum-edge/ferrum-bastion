# Ferrum Edge on a single Compute Engine VM (gcloud)

Status: **experimental, not validated against Google Cloud.**
- `deploy.sh` passes shellcheck, and its dry-run output (the default) has been reviewed.
- `render.sh` renders user-data from the same OpenTofu modules the tested blueprints use.
- No command has ever been executed against a project by the Bastion project (ADR-0009).

For production fleets use the Terraform blueprint
[`gcp-mig-fleet`](../../terraform/blueprints/gcp-mig-fleet/README.md): regional MIG, passthrough
Network Load Balancer, autohealing, rolling updates.

| File | Purpose |
|---|---|
| `render.sh` | Renders the cloud-init user-data with `terraform/modules/common/edge-cloud-init` plus the low-port sysctl (`tofu console` on the provider-less root in `render/`: no cloud calls, no state). It prints the `--secret` arguments `deploy.sh` needs. |
| `deploy.sh` | gcloud walkthrough. **Dry run by default**: it prints each command, and `--execute` runs them. |
| `edge.tfvars.example` | render inputs: version, checksums, mode, settings, Secret Manager references |

## What `deploy.sh --execute` creates

| Resource | Details |
|---|---|
| Service account `<name>-edge` | `roles/secretmanager.secretAccessor` on each `--secret` only. Edge resolves `<SETTING>_GCP = projects/<p>/secrets/<s>/versions/<v>` natively with it (upstream `FEATURES.md`). |
| Firewall `<name>-edge-proxy` | TCP 80/443 (and UDP 443 with `--http3`) from `--proxy-cidr`, targeting the service account, logged |
| Firewall `<name>-edge-deny-admin-ssh` | Denies 9000, 9443 and 22 from anywhere at priority 1000. This beats `default-allow-*` rules (65534). |
| VM `<name>-edge` | Ubuntu 24.04 LTS, Shielded VM, **no external IP** (unless `--public-ip`). OS Login is on, project SSH keys are blocked, the serial port is off, and user-data comes from `render.sh`. |

Edge listens on 80/443 itself, so HTTP/3 `Alt-Svc` advertises the real port. The admin API stays
on `127.0.0.1:9000` (Edge default, `docs/configuration.md:178`).

## Walkthrough

Prerequisites:
- gcloud, authenticated (only for `--execute`).
- OpenTofu for rendering.
- An existing VPC/subnetwork with egress to `github.com` (Cloud NAT) and Private Google Access.
- The secrets already in Secret Manager. Database mode needs at least `FERRUM_DB_URL` and
  `FERRUM_ADMIN_JWT_SECRET`; HTTPS needs a frontend certificate and key.

```bash
cp edge.tfvars.example edge.tfvars          # edit
./render.sh edge.tfvars user-data.yaml      # prints the --secret arguments
./deploy.sh --project demo-dev --zone europe-west1-b --name demo-dev \
  --network shop --subnet projects/demo-dev/regions/europe-west1/subnetworks/edge \
  --proxy-cidr 10.0.0.0/8 --user-data user-data.yaml --stack demo --environment dev \
  --secret projects/demo-dev/secrets/ferrum-edge-db-url --secret projects/demo-dev/secrets/ferrum-admin-jwt \
  --secret projects/demo-dev/secrets/edge-tls-cert --secret projects/demo-dev/secrets/edge-tls-key
# Review the printed commands, then repeat with --execute.
```

A `_GCP` reference without a matching `--secret` grant makes Edge fail at startup. It never runs
without the secret.

Upgrading means rendering with the new version and checksums, then recreating the VM. Compute
Engine runs cloud-init user-data at first boot, and changing the metadata does not reinstall.

**From Edge 1.4.0 or older, a newer version migrates the database.** It concerns `database` and `cp` mode, not `file` and
`dp`. The first instance of 1.5.0 or later migrates the database when it starts, and the old version cannot start on it
any more, so deploying the old version again is no way back. Before you recreate the VM, let nobody write through the
admin API and back up the database with its own tools. Replace every gateway that shares the database in the same
window. To go back, stop all of them, restore that backup, then deploy the old version. The [upgrade
guide](../../docs/guides/upgrading.md#to-the-products-150-releases) has more. From 1.5.0 to 1.7.0 there is no migration.

## Limitations

- A single VM: no load balancer, no zone redundancy, no autohealing.
- With `--public-ip`, clients reach the VM directly. Restrict `--proxy-cidr` accordingly.
- `deploy.sh` is not idempotent: re-running `--execute` fails on resources that already exist.
