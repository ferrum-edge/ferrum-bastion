# Upstream gaps and proposals

Bastion prefers official artifacts. Where an artifact or capability is missing upstream, Bastion
either works around it with a clearly labelled bridge artifact or documents the limitation. Each item
below should move to its owning repository as a focused, separately reviewed proposal. Bastion does not
change other Ferrum repositories directly.

| # | Repository | Gap (verified 2026-12-06) | Bastion workaround | Proposal |
|---|---|---|---|---|
| 1 | ferrum-edge | `ferrum-gateway` / `ferrum-mesh` charts are not published to any Helm or OCI repository (`docs/support_policy.md:106-108`). | Vendor byte-for-byte from the release tag with per-file sha256 (ADR-0007). | Publish both charts as signed OCI artifacts (`oci://ghcr.io/ferrum-edge/charts/...`) in `release.yml`, versioned with the app. |
| 2 | ferrum-edge | Gateway chart has no `image.digest`; digest pinning works only via `image.tag: "vX@sha256:..."`. Mesh chart appends `-ebpf` after a digest and renders invalid references. | Use tag-at-digest for the gateway chart; mesh rendering is not offered yet. | Add `image.digest` (and per-variant digests in the mesh chart). |
| 3 | ferrum-edge | Release image does not `EXPOSE` UDP 8443 for HTTP/3. | Bastion publishes UDP explicitly. | Add `EXPOSE 8443/udp` and document it in `docs/docker.md`. |
| 4 | ferrum-edge | No systemd unit or Linux packages (.deb/.rpm). | `vm/systemd/ferrum-edge.service` + Ansible role. | Ship an official unit (and optionally packages) with the release. |
| 5 | ferrum-edge | Binaries have per-asset `.sha256` only (no aggregate `SHA256SUMS`, no signatures/SBOMs); images are cosign-signed. | Catalog pins sha256 per asset. | Add `SHA256SUMS`, cosign `sign-blob` bundles and SBOMs for binaries. |
| 6 | ferrum-edge | `ferrum-edge reload` without `--pid` needs `pgrep`, missing in distroless (fixed on main after v1.0.1). | Bastion signals PID 1 / uses `docker kill -s HUP`. | Released in the next patch (already on main). |
| 7 | ferrum-edge | No PostgreSQL minimum version documented. | Catalog records "unspecified (CI uses 16)". | Document the supported range. |
| 8 | ferrum-foundry | No Helm chart / Kubernetes manifests. | Bridge chart `kubernetes/helm/charts/ferrum-foundry`. | Adopt the bridge chart upstream (or an equivalent) and publish it. |
| 9 | ferrum-foundry, ferrum-nexus | Secrets are environment-only (no `_FILE` indirection). | Secrets injected as env from Kubernetes Secrets / 0600 env files. | Support `<VAR>_FILE` like Edge. |
| 10 | ferrum-foundry | `deploy/starter/compose.yaml` at v1.0.0 still defaults to the v0.5.6 image digest (fixed on main). | Bastion pins the v1.0.0 digest. | Patch release of the starter. |
| 11 | ferrum-nexus | No published container image (tagged source builds only). | `scripts/build-nexus-image.sh` builds from the exact tagged commit, or the customer supplies a digest. | Publish signed multi-arch images to Docker Hub/GHCR like Foundry. |
| 12 | ferrum-nexus | No Helm chart; no CPU/memory sizing; no numeric runtime UID; only minimum-length checks on secrets (no placeholder refusal). | Bridge chart; conservative defaults; Bastion generates strong secrets. | Add sizing guidance, numeric `USER`, placeholder refusal. |
| 13 | ferrum-contracts | No release assets; no cross-product compatibility matrix; no schema for a whole file-mode document. | Bastion's suite releases record per-product evidence; per-resource schemas used where applicable. | Publish a machine-readable compatibility manifest per contracts tag and a file-mode document schema. |
| 14 | ferrum-migration | Output is file-mode resources, not GitForgeOps `kind/spec` trees; v1.0.1 `ferrum.conf` can be overridden by the official image environment. | Onboarding validates with `ferrum-edge validate` and passes every `ferrum.conf` setting through an explicit env file; `gitforgeops import --from-file` of the output is exercised in `tests/integration/migration` (case I). | Document and support the ferrum-migrate -> `gitforgeops import` pairing; release the `ferrum.env` fix. |
| 15 | ferrum-anvil | No Linux arm64/musl CLI, no container image; acceptance suites must be hand-authored `.anvil` bundles. | Integration runs Anvil only when installed; health checks are built into Bastion. | Publish a CLI container image and a documented bundle format for generated suites. |
| 16 | ferrum-edge-git-forge-ops | No `init`/scaffold command; GitHub Actions only. | `gitops/gitforgeops/bootstrap.sh` (dry-run by default). | Add `gitforgeops init` and GitLab/Azure DevOps templates. |
| 17 | ferrum-migration | The supported Edge version is stated only in prose (README and the org profile matrix); Foundry, Nexus, Alloy, Anvil and GitForgeOps declare their pairings in files (`docs/compatibility.json`, `release/compatibility.env`, contracts `PIN`). | `scripts/suite-release.py` carries Migration's Edge pairing from the previous version and lists it under "verify by hand" for every new release (ADR-0012). | Ship a machine-readable compatibility file (for example `docs/compatibility.json` with `edge.release.version`, as Foundry does) at each release tag. |
