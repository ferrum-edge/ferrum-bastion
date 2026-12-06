# ADR-0008: Provider-native Terraform/OpenTofu modules and blueprints

- Status: accepted
- Date: 2026-12-06

## Decision
- OpenTofu is the default engine (open source, MPL-2.0); Terraform is supported where customers
  already use it. Bastion never bundles either.
- Small modules per provider (`terraform/modules/<provider>/<module>`) compose into runnable root
  configurations (`terraform/blueprints/<blueprint>`). No cross-cloud abstraction layer: inputs are
  the provider's own concepts, passed through from the stack file.
- Brownfield first: every blueprint accepts existing network/subnet/zone/database identifiers and
  creates only what is missing. `ownership: existing` targets render no infrastructure at all.
- Remote state with locking is the customer's (S3 + lockfile/DynamoDB, azurerm, gcs). Bastion
  writes `backend.tf` from the stack file but never creates the backend.
- Static gates: `tofu validate`, `tofu test` with mocked providers, checkov. Real-cloud tests are
  opt-in workflows with budget tags, TTLs and verified cleanup.
