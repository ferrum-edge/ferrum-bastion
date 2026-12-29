# ADR-0006: Secrets are references; values never enter rendered artifacts

- Status: accepted
- Date: 2026-12-06

## Decision
- A secret is a `secretRef` with exactly one source: `generate`, `env`, `file`, `kubernetes`,
  `externalSecret`, `aws`, `azure`, `gcp`, `vault`, `sops`.
- `generate` creates a random value once and keeps it in a local store
  (`.bastion/secrets/<stack>/<env>/generated.env`, directory 0700, file 0600) so later deployments
  reuse it, for every target type; on Kubernetes the value is also written to a Kubernetes Secret.
  Generated Kubernetes TLS material (admin, frontend and control-plane certificates) stays in the
  cluster only. The CLI writes no `.gitignore`: add `.bastion/` to the repository's. Protected
  environments refuse `generate` for compose/vm targets.
- Values are resolved only at deploy time and handed to native tools through the secret store,
  child-process environment, or Kubernetes Secrets - never through command-line arguments, never
  into `rendered/`, the lockfile, plan output, logs or deployment summaries.
- The CLI redacts every resolved value from captured tool output before printing or recording it.
- Where products support it, Bastion prefers native indirection (Edge `_FILE`, `_AWS`, `_AZURE`,
  `_GCP`, `_VAULT`): Edge's settings then hold a reference to that secret, not its value. Foundry and
  Nexus read secrets only from environment variables (upstream gap, proposed upstream).
- Terraform state: blueprints use provider-managed secrets (e.g. RDS-managed master password in
  Secrets Manager) so database passwords are not written to state; backends must be encrypted.
