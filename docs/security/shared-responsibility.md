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
| Upgrades | Ordered, compatibility-checked upgrades with pre-upgrade backups where products support them. | Deciding when to upgrade; maintenance windows; validating in lower environments. |
| Observability | Scrape configs, dashboards and OpenTelemetry examples. | Running and retaining the observability stack. |
| Compliance | Documentation of controls Bastion implements. | Any certification. Bastion makes no SOC 2, HIPAA, PCI DSS or FedRAMP claim. |
