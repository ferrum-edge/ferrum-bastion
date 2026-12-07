# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Verified product catalog for the Ferrum Edge v1.0 family and suite release `2026.12.0`.
- `FerrumStack` v1alpha1 schema, eleven deployment profiles and the render contract.
- Architecture decision records ADR-0001 to ADR-0010.
- Canonical systemd unit for Ferrum Edge on Linux hosts.
- Migration onboarding (`integrations/migration/onboard.sh`) can deploy the step-5 evaluation with
  `ferrum-bastion` when the converted settings are expressible in `ferrum-stack.yaml`; listener ports and
  the evaluation certificate map to `compose.ports` and `frontendTls`, and `--teardown` runs
  `ferrum-bastion destroy`. Covered by tests/integration/migration case J.
- CLI end-to-end tests against real Docker Compose (`make e2e-cli-compose`) and a throwaway kind cluster
  (`make e2e-cli-kind`): deploy, verify, idempotency, drift, secret-leak scan, HTTP/3 (QUIC) and destroy.

### Changed

- Profile statuses follow ADR-0009 (`qualified`, `partial`, `experimental`, `planned`, `unsupported`)
  instead of `supported`, and every profile lists its `spec.evidence`. `local`, `gateway`,
  `api-management` and `migration-evaluation` are `partial` (recorded runs under `tests/`); the others
  are `experimental`, and `mesh` stays `planned`. The Linux VM target is `partial`.
  `scripts/verify-catalog.py` refuses a `partial` or `qualified` profile without existing `tests/`
  evidence. The `enterprise` profile no longer claims backups.
- Azure `edge-vmss-fleet`/`azure-vmss-fleet` and GCP `edge-mig-fleet`/`gcp-mig-fleet` gain
  `enable_http_listener` and `enable_https_listener` (default `true`, as in the AWS fleet). Only enabled
  listeners get load balancer rules or forwarding-rule ports, NSG/firewall ports and `gateway_endpoints`
  entries (`http3` needs the HTTPS listener and `enable_http3`); a disabled listener gets port `0`. The
  plan now fails when the HTTPS listener is enabled without `FERRUM_FRONTEND_TLS_CERT_*`/`KEY_*` (except
  in dp mode), instead of publishing an HTTPS endpoint Edge never binds: add frontend TLS settings or set
  `enable_https_listener = false`.

### Fixed

- `make lint` (yamllint) passes again: over-long catalog and profile lines are folded (the parsed data
  is unchanged) and the byte-exact golden render outputs under `cli/tests/golden/` are no longer linted.

### Security

- Ansible `ferrum_host` reads `/etc/ferrum/bastion.json` before changing a host and refuses one recorded
  for another stack or environment (or not `managed`) instead of overwriting the record; take a host over
  deliberately with `-e bastion_adopt_host=true`. `upgrade.yml` now also requires a matching record.
- CI templates: pull-request plans run with no cloud identity (GitHub plan job without `id-token`, the
  `plan-cloud` job removed; GitLab plan jobs without ID tokens; Azure DevOps plan without a service
  connection, `serviceConnectionPlan` removed). Cloud login happens only in approval-gated deploy jobs.
  `BASTION_AWS_PLAN_ROLE_ARN` is no longer used.
- GitHub Actions version comments now name the exact release (`actions/upload-artifact` v7.0.2,
  `actions/download-artifact` v8.0.2, `Swatinem/rust-cache` v2.9.3); `dtolnay/rust-toolchain` publishes
  no release tags, so its pin is annotated as the `stable` branch commit it is.
- AWS edge fleet and the CloudFormation single instance grant Session Manager through an inline policy
  with only `ssm:UpdateInstanceInformation` and the four `ssmmessages` channel actions instead of
  `AmazonSSMManagedInstanceCore` (which also allows `ssm:GetParameter(s)` on every parameter). Existing
  fleets: the plan replaces the policy attachment with an inline role policy.
- CloudFormation `SecretArns` and `SecretKmsKeyArns` accept full ARNs only (no `*`).
- `cloud-native/aws/render.sh` reads the tfvars file with `-var-file` against edge-cloud-init's own
  variable declarations instead of pasting it into HCL, so it cannot add blocks or call functions.
- Admin and SSH CIDR inputs of the AWS, Azure and GCP fleets reject prefixes shorter than `/8` (IPv4)
  or `/32` (IPv6) (accidental-exposure guard, not a security boundary).
- GCP fleet refuses the Compute Engine and App Engine default service accounts as
  `existing_service_account_email`.
- Azure cloud-native render accepts only Key Vault hosts as `key_vault_uri` (public cloud vaults in
  this render).
- Documented known limitations with tightening steps: database TLS `require` (AWS blueprint, GCP fleet)
  and the Cloud SQL Edge user's `cloudsqlsuperuser` membership (`docs/security/shared-responsibility.md`).
- Opt-in real-cloud qualification: `.github/workflows/cloud-qualification.yml` (manual dispatch only,
  authorization phrase, protected environment with reviewers, OIDC, hard time limit, unconditional
  teardown with an empty-state check) and `tests/qualification/cloud/`. No run has been recorded.
