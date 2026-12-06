# ADR-0007: Vendor upstream charts; ship bridge charts and a Nexus image build

- Status: accepted
- Date: 2026-12-06

## Context
The upstream `ferrum-gateway` and `ferrum-mesh` charts are not published to any chart repository.
Foundry and Nexus ship no Kubernetes artifacts. Nexus publishes no container image.

## Decision
- Vendor `charts/ferrum-gateway` and `charts/ferrum-mesh` byte-for-byte from the Edge release tag
  under `kubernetes/helm/vendor/<chart>/` with `UPSTREAM.md` (repository, tag, commit, per-file
  sha256). `scripts/vendor-upstream-charts.sh` re-vendors and CI verifies the hashes. Local edits
  are forbidden.
- Bastion-authored bridge charts `ferrum-foundry`, `ferrum-nexus` and `bastion-postgres`
  (evaluation only) live under `kubernetes/helm/charts/`, each declaring itself a bridge artifact
  pending upstream ownership.
- Nexus images are built from the exact tagged commit by `scripts/build-nexus-image.sh` (or the
  customer supplies a digest-pinned reference). Built images are referenced by digest.
