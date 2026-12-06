# ADR-0002: Implement the orchestrator as a Rust CLI

- Status: accepted
- Date: 2026-12-06

## Context
A thin orchestration layer is justified: without it customers must hand-assemble ~30 interlocking
settings across three products (shared HS256 admin key under three different variable names,
namespace equality between Edge and Nexus, admin exposure guards, CP/DP identical builds,
forward-only migrations with paired backups). Make/shell wrappers cannot validate this reliably or
run on Windows; a Python tool would need a runtime in air-gapped estates.

## Options
1. Documentation only - leaves every rule to the customer. Rejected (the problem we exist to solve).
2. Shell/Make - not portable to Windows orchestration hosts, weak validation, unsafe quoting.
3. Python - matches ferrum-migration, but needs an interpreter and dependency management on
   orchestration hosts, harder in air-gapped environments.
4. Go - mature ecosystem for this space, but not an organization language.
5. **Rust** - the organization's primary language (Edge, Anvil, Alloy, GitForgeOps), a single
   static-ish binary for Linux/macOS/Windows, strong typing for the stack model, existing org
   conventions (cargo-deny, clippy -D warnings, SBOM + provenance releases).

## Decision
Rust CLI `ferrum-bastion` (workspace under `cli/`), edition 2024, following org rules: no
`unwrap`/`expect`/`panic` in production code, fail closed, never log secrets. It shells out to
native tools with argument vectors (never a shell string), bounded timeouts, and secret redaction.

## Consequences
Contributors need Rust. Native tools remain mandatory dependencies; the CLI checks them (`doctor`).
