# Shipped Kubernetes example on kind

Written by `tests/e2e/cli/kind-example.sh` (real run; never edited by hand).

- Date (UTC): 2026-12-26T03:53:20Z
- Overall: PASS
- Host: Darwin 27.2.0 arm64; kind v0.32.0 go1.26.3 darwin/arm64
- Node image: `kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5`
- CLI: ferrum-bastion 1.4.0, checkout 0a7ff9e1b562
- Examples: of the checkout
- Passed: validate, lock, plan; deploy (images pulled by the node); verify, status; port-forwards (Foundry 200, Edge 404), Foundry token; drift clean; destroy --delete-data;
