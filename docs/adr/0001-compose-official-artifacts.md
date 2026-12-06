# ADR-0001: Compose official artifacts; render native parameters; no runtime agent

- Status: accepted
- Date: 2026-12-06

## Context
Ferrum products are independently released (Edge, Foundry, Nexus, GitForgeOps, Anvil, Alloy,
Migration, Contracts). Customers already standardize on Helm, Terraform/OpenTofu, Ansible, Compose
and cloud-native tools. A new orchestration runtime would compete with those tools and with the
products themselves.

## Decision
- Bastion consumes the products' **official** artifacts (published images by digest, release
  binaries by sha256, upstream Helm charts) and never forks or re-implements product behaviour.
- The `ferrum-bastion` CLI validates a stack file and **renders parameter files for native
  bundles** (Compose env files, Helm values, Ansible vars, Terraform tfvars). It then invokes the
  native tool. Rendered directories carry a README with the exact commands to apply them without
  Bastion (docs/architecture/render-contract.md).
- There is **no Bastion server, agent, operator or SaaS**. Deployed products never depend on
  Bastion at runtime. State that Bastion keeps (lockfile, audit history, deployment lock) lives in
  the customer's repository or working directory; infrastructure state lives in the customer's
  Terraform backend.
- Where an official artifact is missing (Helm charts unpublished, no Foundry/Nexus chart, no
  Nexus image), Bastion fills the gap with a clearly labelled bridge artifact and files an
  upstream proposal (docs/upstream-proposals.md) so the gap can move to its owner.

## Consequences
Bastion stays small and replaceable. Customers can stop using the CLI at any time and keep the
rendered native artifacts. Some features (fleet waves, approvals, drift) are implemented as CLI
orchestration over native tools rather than as a controller.
