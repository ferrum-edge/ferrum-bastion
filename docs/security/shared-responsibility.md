# Shared responsibility

Bastion is software the customer runs; Ferrum Edge LLC operates nothing on the customer's behalf.

| Area | Ferrum Bastion provides | The customer is responsible for |
|---|---|---|
| Artifacts | A catalog of verified digests and checksums; lockfiles; verification of pinned artifacts. | Approving suite releases for their environments; mirroring artifacts for air-gapped sites. |
| Secrets | References, generation for evaluation, redaction, delivery to the target secret store. | Choosing and operating the secret store (Vault, cloud secret managers, External Secrets), rotation policy, access control. |
| Infrastructure | Opinionated, least-privilege blueprints with secure defaults; ownership labels. | Cloud accounts, IAM boundaries, networking policy, quotas, budgets, Terraform backends and their encryption. |
| Kubernetes | Helm releases with security contexts, probes, PodDisruptionBudgets where upstream charts support them. | Cluster hardening, admission policy, etcd encryption, network policy engine, node patching, cert-manager or other PKI. |
| Virtual machines | Ansible roles, a hardened systemd unit, file permissions. | OS patching, SSH access control, host firewall policy, disk encryption. |
| Databases | Evaluation-only PostgreSQL; managed-database blueprints with backups enabled. | Production database operations: sizing, HA, backups, restore testing, retention. |
| Upgrades | Compatibility-checked suite changes: change `spec.suite`, `lock`, review `diff`/`plan`, `deploy` (there is no `upgrade` command, ADR-0011); promotion order and maintenance windows enforced for protected environments. On VMs the Ansible upgrade playbook requires a confirmed backup for products with forward-only migrations. | Deciding when to upgrade; taking and testing the pre-upgrade database backups; validating in lower environments. |
| Observability | Scrape configs, dashboards and OpenTelemetry examples. | Running and retaining the observability stack. |
| Compliance | Documentation of controls Bastion implements. | Any certification. Bastion makes no SOC 2, HIPAA, PCI DSS or FedRAMP claim. |

## Known limitations the customer tightens

These defaults are deliberate trade-offs for a first deployment. Each is documented in the module
README together with the steps below.

| Limitation | Where | Why it is the default | How to tighten it |
|---|---|---|---|
| Edge connects to the database with `FERRUM_DB_TLS_MODE=require`: encrypted, but the server certificate is not verified. | `terraform/blueprints/aws-vm-fleet` (RDS) | RDS certificates chain to the Amazon RDS CAs, which are not in Edge's bundled public roots, and the blueprint does not hold the CA bundle. | Store the regional bundle (`https://truststore.pki.rds.amazonaws.com/<region>/<region>-bundle.pem`) in a Secrets Manager secret and set `database_ca_bundle_secret_arn`: the blueprint then sets `FERRUM_DB_TLS_MODE=verify-full` with `FERRUM_DB_TLS_CA_CERT_SOURCE=aws://<arn>` and grants read on that secret. Details: `terraform/modules/aws/rds-postgres/README.md` ("Known limitation: database TLS"). |
| Same (`database_tls_mode = "require"`). | `terraform/blueprints/gcp-mig-fleet` with `gcp-cloudsql-postgres` | The URL host is the Cloud SQL private IP, so `verify-full` (hostname check) cannot pass; `verify-ca` needs the server CA, which comes from the database blueprint's output. | Set `database_tls_mode = "verify-ca"` and `database_ca_cert_pem` to the `server_ca_cert_pem` output of `gcp-cloudsql-postgres` (upstream: `verify-ca` checks the chain and validity, not the hostname). Re-apply the fleet when Cloud SQL rotates its server CA. Details: `terraform/blueprints/gcp-cloudsql-postgres/README.md` ("Known limitations"). |
| The Edge database user created by `gcp-cloudsql-postgres` is a member of `cloudsqlsuperuser` and has `CREATEROLE` and `CREATEDB` (Cloud SQL docs, "About PostgreSQL users"). | `terraform/modules/gcp/cloudsql-postgres` | Every built-in user created through the Cloud SQL API joins `cloudsqlsuperuser`; the module creates the user that way so the password reaches only write-only arguments and Secret Manager, never state. | Set `create_edge_user = false`, create a plain login role with `psql` that holds only `CONNECT`/`TEMPORARY` on the `ferrum` database and `USAGE`/`CREATE` on its `public` schema, and store its URL in Secret Manager yourself. Step by step: `terraform/blueprints/gcp-cloudsql-postgres/README.md` ("Known limitations"). |
| CIDR inputs reject prefixes shorter than `/8` (IPv4) or `/32` (IPv6) for the admin API and SSH. | AWS, Azure and GCP fleet modules | A guard against accidental world exposure (`0.0.0.0/0`, `0.0.0.0/1`, ...), not a security boundary: a `/8` is still very wide. | List only operator networks, or leave the admin API on loopback (default) and use Session Manager, Bastion or IAP tunnels. |
