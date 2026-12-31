# Ferrum Edge on a single Azure VM (Bicep)

Status: **experimental, Bicep not validated.** No Bicep compiler was available when this was
written: the Bicep CLI was not installed, and the Azure Homebrew tap needed a trust-settings
change that was not made. Neither `az bicep build` nor a what-if deployment has ever run, and the
Bastion project has never deployed it (ADR-0009). Treat `main.bicep` as a reviewed draft and run
`az bicep build --file main.bicep` before first use. `render.sh` **is** exercised: it renders
custom data from the same OpenTofu modules the tested blueprints use.

For production fleets use the Terraform blueprint
[`azure-vmss-fleet`](../../terraform/blueprints/azure-vmss-fleet/README.md): scale set, Standard
Load Balancer, rolling upgrades, automatic repair.

| File | Purpose |
|---|---|
| `main.bicep` | Managed identity, per-secret Key Vault access, NSG, NIC, Ubuntu 24.04 Trusted Launch VM |
| `render.sh` | Renders the VM custom data with `terraform/modules/common/edge-cloud-init` plus the fleet's Azure additions (`tofu console` on the provider-less root in `render/`: no cloud calls, no state) and writes an ARM parameters file with only `customData` |
| `edge.tfvars.example` | render inputs: version, checksums, mode, settings, Key Vault URI and secret names |

## What the deployment creates

| Resource | Details |
|---|---|
| User-assigned identity | Attached to the VM. It gets "Key Vault Secrets User" on each secret in `secretNames`, never on the whole vault. |
| NSG (on the NIC) | Allows TCP 80/443 from `proxyIngressCidrs`, and UDP 443 only with `enableHttp3`. Explicitly denies 9000/9443 (admin) and 22 (SSH). |
| NIC | In an **existing** subnet. No public IP unless `createPublicIp`. |
| VM | Ubuntu 24.04 LTS, Trusted Launch (secure boot, vTPM), SSH key only, boot diagnostics, the rendered custom data |

Settings and why:
- **Secrets.** Edge resolves `_AZURE` references only with a client secret (upstream
  `src/secrets/azure.rs`, v1.0.1 and v1.4.0), so the VM's managed identity cannot be used directly. The custom data
  installs `ferrum-edge-azure-secrets.service`, the same helper as the scale set blueprint. It
  reads the listed Key Vault secrets through IMDS before Edge starts, writes them to
  `/run/ferrum-secrets` (tmpfs, 0440 root:ferrum), and Edge reads `<SETTING>_FILE`. Any
  `FERRUM_*` setting accepts that suffix (upstream `FEATURES.md`, Secrets Management).
- **Ports.** Edge listens on 80/443 itself (`FERRUM_PROXY_HTTP_PORT`/`FERRUM_PROXY_HTTPS_PORT`,
  `docs/configuration.md:127-128`). HTTP/3 `Alt-Svc` therefore advertises the real port. A sysctl
  lets the unprivileged `ferrum` user bind ports from 80 up.
- **Admin API.** It stays on `127.0.0.1:9000` (Edge default, `docs/configuration.md:178`).
  Reach it over SSH port forwarding after opening 22 for your address, or through Azure Bastion.

## Walkthrough (Azure CLI)

Prerequisites:
- Azure CLI with Bicep (`az bicep install`, which downloads the Bicep CLI).
- OpenTofu to render the custom data. No provider is downloaded and no credentials are used.
- An existing subnet with outbound HTTPS to `github.com` (release download) and Key Vault.
- A Key Vault with the **RBAC** permission model in the same resource group, holding the
  secrets. Database mode needs at least `FERRUM_DB_URL` and `FERRUM_ADMIN_JWT_SECRET`. HTTPS
  needs a frontend certificate and key.

```bash
# 1. Render the custom data (edit a copy of the example first).
cp edge.tfvars.example edge.tfvars
./render.sh edge.tfvars customdata.parameters.json

# 2. Validate the template (never done by the Bastion project), then preview.
az bicep build --file main.bicep --stdout >/dev/null
az deployment group what-if -g rg-demo-edge --template-file main.bicep \
  --parameters @customdata.parameters.json \
  --parameters namePrefix=demo-dev stackName=demo environmentName=dev \
    subnetId=/subscriptions/<sub>/resourceGroups/rg-net/providers/Microsoft.Network/virtualNetworks/vnet/subnets/edge \
    proxyIngressCidrs='["10.0.0.0/8"]' sshPublicKey="$(cat ~/.ssh/id_ed25519.pub)" \
    keyVaultName=kv-demo-dev \
    secretNames='["ferrum-edge-db-url","ferrum-admin-jwt","edge-tls-cert","edge-tls-key"]'

# 3. Deploy with the same parameters.
az deployment group create -g rg-demo-edge --template-file main.bicep --parameters ... 

# 4. Check: from a host in the VNet.
curl -fsS http://<privateIpAddress>/ -o /dev/null -w '%{http_code}\n'
```

`key_vault_uri` must be a Key Vault host, `https://<vault-name>.vault.azure.net` without a path:
the VM sends its managed-identity token there, so `render.sh` refuses any other host. The helper
requests tokens for `https://vault.azure.net`, so vaults in other Azure clouds (`.vault.azure.cn`,
`.vault.usgovcloudapi.net`) are refused by this render.

`secretNames` must list the Key Vault secret **names** used in `edge_secrets` (without a
`/<version>` suffix). The two lists are separate inputs because the custom data is rendered before
deployment. The helper fails closed (Edge does not start) if a secret is missing or not readable.

Upgrading means rendering with the new `ferrum_edge_version` and checksums and redeploying.
Azure applies custom data only at provisioning, so **replace** the VM (delete it and redeploy) or
use Bastion's Ansible upgrade playbook, which moves the VM to the Ansible role. That fits only a
VM without Key Vault secrets (`edge_secrets` empty): the role does not run the Key Vault helper.
Carry the custom data inputs forward first (`ansible/README.md`, "Hosts installed by cloud-init").
Redeploying in place does not re-run cloud-init.

**From Edge 1.4.0 or older, a newer version migrates the database.** It concerns `database` and `cp` mode, not `file` and
`dp`. The first instance of 1.5.0 or later migrates the database when it starts, and the old version cannot start on it
any more, so deploying the old version again is no way back. Before you replace or upgrade the VM, let nobody write
through the admin API and back up the database with its own tools. Replace every gateway that shares the database in the
same window. To go back, stop all of them, restore that backup, then deploy the old version. The [upgrade
guide](../../docs/guides/upgrading.md#to-the-products-150-releases) has more. From 1.5.0 to 1.7.0 there is no migration.

## Scanner results

`checkov --framework bicep -f main.bicep` (checkov 3.4.14) parses the template and reports 30
passed and 2 failed. Its Bicep runner honors neither parameter values nor inline skip comments,
so the two failures are justified here instead:
- CKV_AZURE_97 and CKV_AZURE_151 (encryption at host): opt-in through `encryptionAtHost`,
  because it needs the `Microsoft.Compute/EncryptionAtHost` feature registered on the
  subscription. Managed disks are always encrypted at rest, and Edge secrets live only on tmpfs.

## Limitations

- A single VM: there is no load balancer and no zone redundancy, and maintenance means downtime.
- No health-based repair. Use the scale set blueprint for that.
- The custom data holds no secret values, but anyone who can read the VM model can read the
  setting names and Key Vault URLs.
