# ADR-0003: Versioned declarative stack specification

- Status: accepted
- Date: 2026-12-06

## Decision
- One file, `ferrum-stack.yaml`, `apiVersion: bastion.ferrumedge.com/v1alpha1`, `kind: FerrumStack`,
  validated by `schemas/ferrum-stack.v1alpha1.schema.json` (JSON Schema 2020-12, strict) and then
  by semantic rules (compatibility, secrets, protected environments).
- Hierarchy: organization -> business unit (metadata) -> environment -> target (region, cluster or
  VM group, role). Products, databases, secrets, observability and backup are declared once and
  overridden per environment.
- Precedence (lowest to highest): built-in defaults < profile defaults < stack `spec` < inherited
  environment overrides (`inherits` chain, root first) < the environment's own `overrides`. Maps
  merge recursively; arrays and scalars replace. The merged result is re-validated against the
  schema, so an override can never produce an invalid stack.
- Secrets are always references (ADR-0006). Infrastructure inputs are provider-native and passed
  through (ADR-0008); Bastion does not invent a universal cloud vocabulary.
- `v1alpha1` may change incompatibly before `v1`; every change ships a migration note. (Amended by
  ADR-0013: from release 1.4.0 on, `v1alpha1` changes only by addition within a major version.)
