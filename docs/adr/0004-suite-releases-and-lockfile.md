# ADR-0004: Suite releases, compatibility enforcement and lockfiles

- Status: accepted
- Date: 2026-12-06

## Context
Upstream products pin each other by exact versions (Foundry v1.0.0, Nexus v1.0.0 and GitForgeOps
v1.0.1 all pin Edge v1.0.1 image digest `sha256:c86003cf...` and `contracts-edge-1.0.1`). Edge CP and DP
must run an identical build. ferrum-contracts publishes no cross-product matrix.

## Decision
- `catalog/releases/<YYYY.MM.N>.yaml` defines a **suite release**: one version per product, each
  pairing backed by evidence from the product's own release (`evidence:`). A stack selects exactly
  one suite. Bastion refuses product versions outside the selected suite. (Amended by ADR-0012: the
  catalog holds several suites, the current one is the newest stable, supported suite, a suite's
  `upgradeFrom` defines the moves `lock` accepts, and the lock's catalog digest covers only the
  selected suite's facts.)
- `ferrum-stack.lock` records exact artifacts (digests, sha256, commits, vendored chart hashes,
  contracts version, spec digest). Deploys use only the lock. The lock changes only through
  `ferrum-bastion lock` (`deploy --update-lock` is refused for protected environments) and is
  reviewed like code; `lock --check` and every deploying command refuse a missing or stale lock.
- New upstream releases never upgrade a stack automatically. A new suite release enters the catalog
  only through a reviewed pull request after integration tests; customers adopt it by changing
  `suite:` and re-locking. The scheduled `catalog-drift` workflow only re-verifies the pinned
  digests and checksums; it never edits the catalog or opens pull requests.
- Upgrade ordering is derived from the catalog: backups first; Edge CP before DPs (same window);
  Edge before Foundry/Nexus; Nexus migrations with all Nexus instances stopped. (Amended by
  ADR-0011: there is no `upgrade` command; a suite change is applied by `deploy`, and backups are
  the operator's, taken with the database service's own tools.)
