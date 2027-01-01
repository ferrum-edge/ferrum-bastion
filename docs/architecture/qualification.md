# Qualification

Every deployment target, infrastructure provider, Terraform blueprint and profile in Bastion carries
exactly one qualification status (ADR-0009). The status says what has actually been exercised, not
what the artifacts are meant to do.

## Statuses

| Status | Meaning | Required evidence | CLI behaviour |
|---|---|---|---|
| `qualified` | Full lifecycle exercised end to end: provision (when applicable), deploy, verify, upgrade, rollback, destroy. | A CI job that runs on every change, or a dated record under `docs/qualification/` naming the versions, commands, environment and results. | Runs normally. Nothing is `qualified` yet: upgrade and rollback are procedures (ADR-0011), and the four recorded upgrades with their recovery ran by hand: [suite 2026.12.0 to 2026.12.1](../qualification/2026-12-26-suite-upgrade.md) on Compose and one-node kind, without pending migrations, [2026.12.1 to 2026.12.2](../qualification/2026-12-29-suite-upgrade.md) and [2026.12.2 to 2026.12.3](../qualification/2026-12-30-suite-upgrade.md), with database migrations, and [2026.12.3 to 2027.01.0](../qualification/2027-01-01-suite-upgrade.md), without any; the last three also on two systemd containers as VM targets. None covers a real host, a managed cluster or a cloud. |
| `partial` | Some lifecycle operations exercised against real infrastructure (for example deploy, verify and destroy); others validated only statically. | A results file written by a test under `tests/` (named in the profile's `spec.evidence` or the provider's `evidence`) and a dated record under `docs/qualification/`, scoped to the operations it lists. | Runs normally. |
| `experimental` | Artifacts exist and pass static validation (`tofu validate`, `helm lint`, `ansible-lint`, schema checks, policy scans) but have never been applied to real infrastructure by the project. | Static checks in CI. | Prints a warning before acting; protected environments additionally require `--allow-experimental`. |
| `planned` | On the roadmap. Nothing ships. | None. | Refused (exit 3, BST-2013/BST-2015). |
| `unsupported` | Not planned. | None. | Refused (exit 3). |
| `qualified-for-tests` | A local cluster type used only by Bastion's own test suite (kind). | The e2e job that uses it. | Not a customer target. |

## What does not count as evidence

- A successful `ferrum-bastion render`, `helm template`, `tofu plan`, `tofu validate` or
  `ansible-playbook --check`. These prove that artifacts are well formed, not that a deployment works.
- A deployment that was never verified (health endpoints, admin API reachability, end-to-end request
  through the gateway) or never destroyed cleanly.
- A test against a mock of the target API.

## Recording evidence

A qualification record lives at `docs/qualification/<date>-<target>.md` and states:

1. Bastion commit, suite release and lock digest.
2. Target and environment (cluster version, cloud region, instance types, tool versions).
3. Exact commands run and their exit codes.
4. Verification results (`ferrum-bastion verify` output, Anvil results if run).
5. Timings and resource footprint where measured (see `docs/benchmarks.md`).
6. Teardown result, including a check that no `managed` resources remain.
7. Known limitations observed.

CI jobs that qualify a target upload their evidence (deployment summary, redacted logs) as workflow
artifacts; the status in `catalog/providers.yaml` names the job in `evidence`.

## Real-cloud qualification

Real-cloud runs create billable resources and are therefore never automatic. They run only through
the `cloud-qualification` workflow, which requires a manual dispatch, an explicit authorization
phrase, a protected GitHub environment with required reviewers, short-lived OIDC credentials,
per-step workflow time budgets and an `if: always()` teardown step. These are workflow budgets, not
provider-enforced auto-termination: if teardown fails or times out, billable resources remain and
charges continue until recovery teardown or manual deletion succeeds. See
`docs/qualification/README.md`.

## Changing a status

A pull request that changes a status in `catalog/providers.yaml` or a profile must include the
evidence (or the CI job that produces it) and update `docs/STATUS.md` in the same change. Downgrades
(for example after an upstream change breaks a path) need no evidence and should happen promptly.
