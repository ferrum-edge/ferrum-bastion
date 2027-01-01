# ADR-0010: License Bastion like the rest of the Ferrum suite (pending legal confirmation)

- Status: accepted
- Date: 2026-12-06

## Context
All eight Ferrum repositories use the byte-identical PolyForm Noncommercial 1.0.0 `LICENSE` plus
`LICENSE-COMMERCIAL.md` (commercial use requires a license from Ferrum Edge LLC). No product
implements license keys or activation.

Update (2027-01-01): Ferrum Alloy and Ferrum Anvil moved to Apache-2.0 on `main` and for every
release after 1.7.0.
That does not change this decision: Bastion follows Ferrum Edge and the other products.

## Decision
- Bastion uses the same dual-license files and the same `Required Notice` line.
- Bastion does not invent license activation, does not collect license keys, and adds no telemetry.
- Rendered artifacts are derived from Bastion templates; their use is governed by the same terms.
- Orchestrated tools keep their own licenses (catalog/dependencies.yaml); Terraform (BUSL-1.1) is
  supported but never bundled, OpenTofu (MPL-2.0) is the default.

## Escalation (unresolved, owner: Ferrum Edge LLC)
Whether deployment tooling should carry a more permissive license (for example Apache-2.0) so
customers can freely modify and keep generated infrastructure code is a commercial decision this
project does not make. See docs/licensing.md.
