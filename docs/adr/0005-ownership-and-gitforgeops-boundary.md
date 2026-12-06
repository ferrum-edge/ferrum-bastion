# ADR-0005: Infrastructure ownership model and the GitForgeOps boundary

- Status: accepted
- Date: 2026-12-06

## Decision
- Every resource Bastion touches is `managed` (Bastion created it and may change or destroy it),
  `referenced` (used, never modified or destroyed) or `external` (owned by another system).
  Ownership is recorded as labels/tags (render contract section 7) and in the plan.
- `destroy` acts only on `managed` resources of the named stack and environment, requires the
  environment name to be typed (or `--confirm <environment>` in CI), and refuses protected
  environments unless `--allow-protected` is also given. Databases and persistent volumes are never
  deleted unless `--delete-data` is given.
- **Bastion owns infrastructure and application deployment. GitForgeOps owns gateway resources**
  (proxies, consumers, upstreams, plugin configs). Bastion never writes gateway resources through
  the admin API. File-mode resources documents are customer content that Bastion only mounts.
- When Nexus and GitForgeOps are both enabled on the same Edge namespace, GitForgeOps must run
  `ownership.mode: shared` (an `exclusive` apply prunes Nexus-created proxies and consumers);
  validation rejects the conflicting combination.
