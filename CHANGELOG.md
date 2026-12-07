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
