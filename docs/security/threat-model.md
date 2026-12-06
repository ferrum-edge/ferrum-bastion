# Threat model

Scope: the `ferrum-bastion` CLI, the native bundles it renders (Compose, Helm, Ansible, OpenTofu),
and the deployments they produce. The Ferrum products themselves have their own threat models in
their repositories.

## Assets

| Asset | Where it exists | Impact if disclosed or altered |
|---|---|---|
| Edge admin JWT key (shared HS256 key used by Edge, Foundry, Nexus, GitForgeOps) | Target secret store; product process environment or mounted file | Full control of gateway configuration. |
| CP/DP gRPC JWT key | Target secret store | Rogue data plane can receive configuration (including upstream credentials). |
| Database credentials and connection URLs | Target secret store; managed DB service; Terraform state (only where a provider cannot avoid it) | Read/write of all gateway or portal state. |
| TLS private keys (frontend, admin, CP/DP, generated evaluation CA) | Kubernetes Secrets, host files (0600), customer PKI | Impersonation of gateway or admin API. |
| Cloud and cluster credentials | Operator workstation / CI runner only (never stored by Bastion) | Infrastructure takeover; billable resource creation. |
| `ferrum-stack.yaml` and `ferrum-stack.lock` | Customer repository | Tampering changes what gets deployed (images, exposure). |
| Bastion history, run records, summaries | `.bastion/` on the operator machine | Disclosure of topology (no secret values by design). |

## Trust boundaries

1. Operator (or CI runner) ↔ Bastion CLI: the operator is trusted; inputs files are trusted only after
   schema and semantic validation.
2. Bastion CLI ↔ native tools (docker, helm, kubectl, ansible-playbook, tofu): invoked as child
   processes with argument vectors and explicit contexts; their output is untrusted text and is
   redacted before being shown or recorded.
3. Bastion ↔ artifact sources (registries, GitHub releases): untrusted networks; integrity comes from
   digests and sha256 values in the catalog and lockfile.
4. Deployed products ↔ their clients: governed by product configuration that Bastion renders (admin
   exposure, TLS, allowlists).

## Threats and mitigations

| # | Threat | Mitigation | Where enforced |
|---|---|---|---|
| T1 | Secret values leak into Git through rendered files, the lockfile or plans. | Secrets are references; render output contains only reference names; generated values live in a 0700/0600 git-ignored store or the target secret store. | ADR-0006; CLI secret handling; `.gitignore`; gitleaks in CI. |
| T2 | Secrets leak through process listings or CI logs. | Values never placed in argv; passed through files, environment of the child process or Kubernetes Secrets; captured output redacted. | CLI exec layer. |
| T3 | Tampered or substituted image/binary. | Images by digest; binaries and archives by sha256; vendored charts with per-file sha256; signature metadata recorded in the catalog for verification with cosign where upstream signs. | `catalog/`, lockfile, `scripts/verify-vendored-charts.sh`, `make catalog-online`. |
| T4 | Admin API exposed to the internet. | Admin listeners stay private: loopback/private network on Compose and VMs with an allowlist; ClusterIP plus TLS on Kubernetes; Bastion never creates a public admin endpoint, and validation rejects one for protected environments. | Profiles, render contract, semantic validation. |
| T5 | Default or weak credentials in production. | No default passwords anywhere; generated secrets are random (≥ 32 bytes); protected environments refuse locally generated secrets for Compose/VM targets and require an external secret source. | Schema, semantic validation. |
| T6 | Accidental destruction of customer infrastructure or data. | Ownership classes; destroy acts only on `managed` resources of the named stack/environment; typed confirmation; protected environments need an extra flag; data deletion needs `--delete-data`. | ADR-0005; CLI destroy. |
| T7 | Uncontrolled fan-out across a fleet (a bad change everywhere at once). | Waves, `maxParallel`, `haltOnFailure`, approvals for protected environments, promotion gates, deployment locks. | CLI orchestration. |
| T8 | Concurrent operators corrupt state. | Per-stack/environment lock (local lock file; Kubernetes Lease on clusters); Terraform backend locking. | CLI lock; blueprints. |
| T9 | Supply-chain compromise of Bastion itself. | Pinned GitHub Actions by SHA; `cargo deny`; SBOM, checksums and keyless signatures on releases; least-privilege workflow permissions. | `.github/workflows/`, `deny.toml`. |
| T10 | Over-privileged cloud identities. | Blueprints create narrowly scoped instance identities; documentation lists the operator permissions needed per blueprint; CI uses short-lived OIDC credentials. | `terraform/`, `docs/security/`. |
| T11 | Terraform state reveals secrets. | Provider-managed secrets (e.g. RDS-managed master password) so passwords are not in state where avoidable; encrypted remote backends required for protected environments. | ADR-0006, ADR-0008, blueprints. |
| T12 | Unauthorized load generation against production. | Anvil load tests require explicit enablement and bounds (duration, rate, concurrency) and refuse protected environments unless explicitly allowed. | Anvil integration. |
| T13 | Silent production cutover during migration. | Migration onboarding stops before traffic changes; cutover is a documented manual step. | Migration integration. |
| T14 | Telemetry or data exfiltration by tooling. | Bastion sends no telemetry and contacts only the registries, release URLs and targets the operator configures. | ADR-0001. |

## Residual risks (customer responsibility)

- Secrets exist in clear text inside the target's secret store (Kubernetes Secrets are base64, not
  encrypted, unless the cluster encrypts etcd), in product process environments, in database
  backups and possibly in Terraform state. Protect these stores.
- The operator machine or CI runner holds cloud and cluster credentials while Bastion runs.
- Foundry and Nexus read secrets only from environment variables (upstream gap), visible to anyone
  who can inspect the container's environment.
- Evaluation components (bundled PostgreSQL, generated CA) are not production-grade.

See also: [shared responsibility](shared-responsibility.md), [secrets](secrets.md),
[hardening](hardening.md).
