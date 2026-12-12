# ADR-0009: Honest qualification status for providers and profiles

- Status: accepted
- Date: 2026-12-06

## Decision
Every target, provider, blueprint and profile carries one status: `qualified`, `partial`,
`experimental`, `planned`, `unsupported` (catalog/providers.yaml, profiles/*/profile.yaml). A
successful render is never evidence of a working deployment. Status upgrades require recorded
evidence (a CI job, or a results file written by a test under `tests/` plus a dated record under
docs/qualification/; `scripts/verify-catalog.py` refuses `partial`/`qualified` profiles without
it). The CLI refuses `planned` and `unsupported` targets and prints a warning for `experimental`
ones. docs/STATUS.md is the single implementation-status document.
