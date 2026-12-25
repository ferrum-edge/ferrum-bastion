# Security policy

## Reporting a vulnerability

Please do not report a security problem in a public issue, discussion, or pull request, and don't
disclose it publicly before a fix is available.

Report it privately:

1. Through GitHub private vulnerability reporting: on this repository's **Security** tab, choose
   **Report a vulnerability** (<https://github.com/ferrum-edge/ferrum-bastion/security/advisories/new>),
   where the button is shown.
2. Otherwise, by email to **contact@ferrumedge.com** with "Security" in the subject line.

Include the Bastion version or commit, the target type (compose, kubernetes, vm, infrastructure
blueprint), the relevant part of your `ferrum-stack.yaml` with secrets removed, steps to reproduce, and
the impact you believe the issue has. Don't include live credentials, private keys, tokens, Terraform
state or rendered secret stores.

We aim to acknowledge a report within **5 business days** and keep you informed through triage and the
fix. Fixes are published as GitHub Security Advisories on this repository. We credit reporters unless
you ask us not to.

Vulnerabilities in a Ferrum product itself (Edge, Foundry, Nexus, ...) belong to that product's
repository; report them there.

## Supported versions

| Version | Security updates |
|---|---|
| Newest release of the newest major version | supported: a fix of any severity ships in the next patch or minor release, cut from `main` |
| Every earlier release | unsupported: no backports; install the newest release |
| `main` | development branch; fixes land here first, but it is not a release |

The first public release is 1.4.0. The [support policy](docs/support-policy.md) has the full rules,
including what a new release keeps compatible. Verify what you download as
[the installation guide](docs/guides/installation.md) describes.

## Security model

- Bastion runs only on the operator's workstation or CI runner. It installs no agent and opens no
  listener. It sends no telemetry.
- Secrets are references (`docs/security/secrets.md`). Resolved values are written only to the target's
  secret store and are redacted from captured tool output; they never appear in rendered artifacts,
  lockfiles, plans, history or summaries.
- Artifacts are pinned by digest/sha256 in `catalog/` and `ferrum-stack.lock`.
- Destructive operations act only on resources Bastion manages and require explicit confirmation.

See `docs/security/` for hardening guidance (`hardening.md`), the shared-responsibility model and where
secrets can still exist (`secrets.md`: Terraform state, Kubernetes Secrets in etcd, the local
`.bastion/secrets/` store for Compose and VM targets, and your backups).
