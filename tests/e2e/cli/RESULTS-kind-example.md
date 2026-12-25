# Shipped Kubernetes example on kind

Written by `tests/e2e/cli/kind-example.sh` (real run; never edited by hand).

- Date (UTC): 2026-12-25T19:06:26Z
- Overall: PASS
- Host: Darwin 27.2.0 arm64; kind v0.32.0 go1.26.3 darwin/arm64
- Node image: `kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5`
- CLI: ferrum-bastion 0.1.0, checkout 8f139255fe8f
- Examples: of an extracted bundles archive
- Passed: validate, lock, plan; deploy (images pulled by the node); verify, status; port-forwards (Foundry 200, Edge 404), Foundry token; drift clean; destroy --delete-data;
