# CI/CD pipelines that run Ferrum Bastion

Templates for running `ferrum-bastion` from the CI system a customer already uses. Every template
follows the same model:

| Event | What runs | Approval |
|---|---|---|
| Pull / merge request | `ferrum-bastion validate`, `lock --check`, `plan --env <env> -o json` per environment; plan JSON kept as an artifact | none (no cloud identity, no cluster access) |
| Merge to `main` | plan, then **deploy** per environment in order (staging, then production), then `verify` | human approval before each deploy, enforced by the CI platform's environment feature |

The deploy step re-plans with the same lockfile and **refuses to deploy if the plan differs from the
plan that was approved** (`scripts/bastion-deploy.sh`), so an approval always covers exactly what runs.
The lockfile only changes through `ferrum-bastion lock` in a reviewed pull request (ADR-0004);
pipelines never update it.

| Path | Platform |
|---|---|
| [`github-actions/bastion-reusable.yml`](github-actions/bastion-reusable.yml) | GitHub Actions reusable workflow (`on: workflow_call`) |
| [`github-actions/example-caller.yml`](github-actions/example-caller.yml) | Caller: plans on PRs, staging then production deploys on `main` |
| [`gitlab-ci/.gitlab-ci.yml`](gitlab-ci/.gitlab-ci.yml) | GitLab CI: MR plans, manual deploy jobs on protected environments |
| [`azure-devops/azure-pipelines.yml`](azure-devops/azure-pipelines.yml) | Azure Pipelines: deployment jobs on Environments with approvals and checks |
| [`jenkins/Jenkinsfile`](jenkins/Jenkinsfile) | Jenkins declarative pipeline with `input` approval gates |
| [`scripts/`](scripts/) | Shared shell steps used by all four (copy to `ci/ferrum-bastion/` in your repository) |
| [`validate.sh`](validate.sh) | Lints everything here (see "Validation") |

## Bastion command surface (read this first)

The pipelines call only these commands:

| Command | Used in | Source |
|---|---|---|
| `ferrum-bastion validate` | plan | `docs/architecture/overview.md` (validate stage) |
| `ferrum-bastion lock --check` | plan and deploy (exit 3 if the lock is missing or stale) | ADR-0004; `cli/README.md` |
| `ferrum-bastion plan --env <env> -o json` | plan and deploy (approved-plan comparison) | `render-contract.md` section 6 (Plan JSON: `steps[]`, `lockDigest`, `renderDigest`) |
| `ferrum-bastion deploy --env <env> --confirm <env> --non-interactive` | deploy | `render-contract.md` section 6 (refuses a missing or stale lock) |
| `ferrum-bastion verify --env <env>` | deploy (post-deploy verification) | `render-contract.md` section 2 (`status`/`verify` service names) |

`--update-lock` (render-contract section 6) is never passed: pipelines must not change the lock.

Commands run from the directory holding `ferrum-stack.yaml` (`STACK_DIR`); no stack-file flag is
assumed. `destroy` is deliberately absent from every pipeline: it needs `--confirm <environment>` and,
for protected environments, `--allow-protected` (ADR-0005), and should stay a human action.

`scripts/bastion-deploy.sh` passes `--confirm <env> --non-interactive` to `deploy`: protected
environments refuse a non-interactive deploy without it (exit 5), and the CI platform's approval of
the deploy job is the human confirmation. Maintenance windows still apply (exit 5 outside the
window); the scripts never pass `--ignore-maintenance-window`, `--update-lock` or `--force-unlock`.

The approved-plan comparison is exact. Plans show paths relative to the stack directory and carry
`renderDigest` (sha256 over the CLI version, the lock digest, every rendered file and the mounted
Edge resources document), so a plan made in another checkout compares equal only when the same
parameters would be applied. Make the plan and the deploy on the same runner image: the Compose
command (`docker compose` or `docker-compose`) found on the runner is part of the plan.

For environments that declare `promotesFrom: staging`, there are two ways to supply staging
promotion evidence without exporting `.bastion/secrets/`:

- **Shared persistent state (recommended for concurrent pipelines):** set `BASTION_STATE_DIR` (or
  the GitHub Actions `bastion-state-dir` input) to a shared `--state-dir` path so both
  `bastion-plan.sh` and `bastion-deploy.sh` use the same state directory and read/write the
  authoritative journal directly (keep `.bastion/secrets/` private or use external secret stores
  rather than `generate: {}`).
- **Per-run history artifacts (default when `BASTION_STATE_DIR` is unset):** the GitHub Actions,
  GitLab CI and Azure DevOps templates transfer only `$STACK_DIR/.bastion/history/` from staging to
  production and guard against stale snapshots:
  - GitHub Actions: `example-caller.yml` serializes `push` runs on `main` with a workflow-level
    `concurrency` group (held across Environment approval), and `bastion-reusable.yml` refuses
    job-level reruns (`github.run_attempt != '1'`) against a frozen staging artifact.
  - GitLab CI: `resource_group: ferrum-bastion-release` prevents staging and production jobs from
    executing concurrently, and `deploy:production` queries the GitLab Deployments API
    (`environment=staging&order_by=updated_at&sort=desc&per_page=100`, ignoring unstarted
    `blocked`/`created` approval gates and `canceled`/`failed` rows whose `deployable.started_at`
    is explicitly `null`, while keeping `running`/`success` and failing closed on any started
    failure/cancellation or row whose start state cannot be determined) using
    `BASTION_GITLAB_API_TOKEN`
    — which MUST be configured as a **masked, protected CI/CD variable scoped strictly to the
    `production` environment** (never `All (default)` or merge-request pipelines) backed by a
    Reporter-role project access token with `read_api` scope (also enable GitLab's "Skip outdated
    deployment jobs" setting).
  - Azure DevOps: `deploy_production` queries the Azure DevOps Builds API to refuse promoting a
    frozen artifact if a newer `main` run has superseded the current build.
  In Jenkins, back `BASTION_STATE_DIR` with shared storage across the staging and production stages.

Pin one [release](https://github.com/ferrum-edge/ferrum-bastion/releases) of the CLI. Within a major
version these commands, their flags and their exit codes stay compatible
([support policy](../docs/support-policy.md)).

### Installing the CLI

`scripts/install-ferrum-bastion.sh` installs one pinned release asset and verifies its sha256 before
use. It fails closed when `BASTION_VERSION`, `BASTION_ASSET` or `BASTION_SHA256` is empty or malformed;
there are no defaults. Take the sha256 from the release's `SHA256SUMS` after verifying its signature
([installation guide](../docs/guides/installation.md)). It runs with Bash 3.2 or later, so with the one
macOS ships. Download URL pattern:
`https://github.com/ferrum-edge/ferrum-bastion/releases/download/<BASTION_VERSION>/<BASTION_ASSET>`.
Air-gapped runners set `BASTION_LOCAL_ASSET` to a mirrored copy (still sha256-verified). The asset may
be a raw executable or a `.tar.gz` containing exactly one `ferrum-bastion` file.

## Identity and secrets

- **No long-lived cloud keys.** Clouds are reached with OIDC federation, in deploy jobs only:
  GitHub `id-token: write` + `aws-actions/configure-aws-credentials` / `azure/login` /
  `google-github-actions/auth`; GitLab `id_tokens:`; Azure DevOps workload identity federation
  service connections; Jenkins agent workload identity (IRSA, AKS/GKE workload identity).
- **Plans get no cloud identity.** `ferrum-bastion plan` validates, renders and orders steps
  locally; it calls no cloud or cluster API. Plan jobs run the pull request's own copy of
  `ci/ferrum-bastion/*.sh`, so none of the templates gives them an OIDC token, a service
  connection, a cluster login or a credential binding (GitHub: `contents: read` only). Keep it that
  way when you adapt a template.
- **One deploy identity per environment**, whose trust is restricted to the approved deploy job:
  GitHub subject `repo:<owner>/<repo>:environment:<env>` (issued only to jobs bound to that
  environment, after its reviewers approve); GitLab claims `project_path`, `ref`, `ref_protected`,
  `environment`, `environment_protected`; Azure DevOps: approvals and branch control on both the
  Environment and the deploy service connection; Jenkins: workload identity only on the agents
  that run deploy stages.
- **Stack secrets are not CI secrets.** `ferrum-bastion` resolves `secretRef`s itself at deploy time
  (ADR-0006: `aws`, `azure`, `gcp`, `vault`, `externalSecret`, `kubernetes`, ...). Prefer those over
  `env:` references, so no gateway JWT key or database password passes through the CI system.
  Never print resolved values; the CLI redacts them from captured tool output.
- Kubernetes targets: the stack names an explicit `kubernetes.context`; `scripts/cluster-login.sh`
  creates exactly that context for EKS (`aws eks update-kubeconfig --alias`) or AKS
  (`az aks get-credentials --context`, plus `kubelogin convert-kubeconfig -l azurecli` when present).
  GKE and other clusters: create the context with your provider tooling before the deploy step.

### Required variables (names only; none is a secret)

| Platform | Variables |
|---|---|
| GitHub Actions | repository/environment variables `BASTION_VERSION`, `BASTION_ASSET`, `BASTION_SHA256`, `BASTION_AWS_REGION`, `BASTION_AWS_DEPLOY_ROLE_ARN`, `BASTION_STAGING_EKS_CLUSTER`, `BASTION_PRODUCTION_EKS_CLUSTER` (example uses AWS; deploy jobs only; for Azure pass `azure-client-id`, `azure-tenant-id`, `azure-subscription-id`; for GCP `gcp-workload-identity-provider`, `gcp-service-account`). GitHub Environments `staging`, `production`. No GitHub secrets. |
| GitLab CI | CI/CD variables `BASTION_CI_IMAGE` (digest-pinned), `BASTION_VERSION`, `BASTION_ASSET`, `BASTION_SHA256`, `AWS_REGION`, `BASTION_AWS_DEPLOY_ROLE_ARN`, `BASTION_STAGING_EKS_CLUSTER`, `BASTION_PRODUCTION_EKS_CLUSTER` (or `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` / `GCP_WORKLOAD_IDENTITY_PROVIDER`, `GCP_SERVICE_ACCOUNT`), plus either `BASTION_STATE_DIR` (shared state) or `BASTION_GITLAB_API_TOKEN` configured as **masked, protected, and scoped strictly to the `production` environment** (Reporter role, `read_api` scope, never exposed to MR/plan jobs). Protected environments `staging`, `production`. |
| Azure DevOps | variable group `ferrum-bastion`: `BASTION_VERSION`, `BASTION_ASSET`, `BASTION_SHA256`, `BASTION_AKS_RESOURCE_GROUP`, `BASTION_STAGING_AKS_CLUSTER`, `BASTION_PRODUCTION_AKS_CLUSTER`; pipeline parameter `serviceConnectionDeploy` (workload identity federation; deployment jobs only); Environments `ferrum-staging`, `ferrum-production`. |
| Jenkins | job/folder environment `BASTION_CI_IMAGE` (digest-pinned), `BASTION_VERSION`, `BASTION_ASSET`, `BASTION_SHA256`; Secret-file credentials `ferrum-bastion-kubeconfig-staging`, `ferrum-bastion-kubeconfig-production` (kubernetes targets only); approver group `ferrum-deployers`. |

## Approval model per platform

| Platform | Gate | Where it is configured |
|---|---|---|
| GitHub Actions | deploy jobs declare `environment: <env>` | Settings > Environments: required reviewers, prevent self-review, deployment branches = `main` |
| GitLab CI | deploy jobs are `when: manual` with `environment:` and a `resource_group` | Settings > CI/CD > Protected environments: allowed to deploy, required approvals (Premium/Ultimate) |
| Azure DevOps | `deployment` jobs target an Environment | Pipelines > Environments > Approvals and checks (approvers, branch control, exclusive lock) |
| Jenkins | `input` steps with `submitter: 'ferrum-deployers'`, run without an agent | Job/folder authorization for the submitter group |

The YAML/Jenkinsfile cannot weaken these gates; they live in platform settings that the pipeline file
does not control.

## Boundary with GitForgeOps

These pipelines deploy infrastructure and applications only. **Bastion never writes gateway resources**
(proxies, consumers, upstreams, plugin configs; ADR-0005). Gateway configuration changes go through the
customer's GitForgeOps repository and the workflows shipped with GitForgeOps (upstream
`ferrum-edge-git-forge-ops/.github/workflows/`: `validate-pr.yml`, `apply-on-merge.yml`,
`drift-check.yml`, ...), which use their own gateway admin credentials (for example the
`FERRUM_ADMIN_JWT_SECRET` secret those workflows read). Do not add GitForgeOps admin credentials to
a Bastion pipeline, and do not call GitForgeOps from one.

## Pinning

| Item | Pin |
|---|---|
| `actions/checkout` | `3d3c42e5aac5ba805825da76410c181273ba90b1` (v7.0.1) |
| `actions/upload-artifact` | `cf430e030ddbb5b0abf93d22962f4752f3646cd9` (v7.0.2) |
| `actions/download-artifact` | `9000827ccba6bdab643e8b6fd33ac0654aef8333` (v8.0.2) |
| `aws-actions/configure-aws-credentials` | `dc15517bef6b1d2dbba9c6871a971c61ecfbc08e` (v6.3.2) |
| `azure/login` | `a641126d1b8aa4d1fa005f4f92df94a3a4c4c906` (v3.1.0; annotated tag dereferenced to its commit) |
| `google-github-actions/auth` | `7c6bc770dae815cd3e89ee6cdf493a5fab2cc093` (v3.0.0) |
| GitLab guard job image | `docker.io/library/alpine:3.23@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2` |
| GitLab / Jenkins job image | customer-supplied `BASTION_CI_IMAGE`, refused unless pinned by `@sha256:` |
| Azure DevOps tasks (`AzureCLI@2`) | major version only; Azure DevOps cannot pin tasks to a commit |

Action SHAs were resolved on 2026-12-06 from each repository's latest release with
`gh api repos/<owner>/<repo>/git/ref/tags/<tag>` (annotated tags dereferenced with `git/tags/<sha>`).
Runner images are pinned by label (`ubuntu-24.04`), not by digest.

## Validation

`pipelines/validate.sh [--jenkins]`. Results of the run on 2026-12-06 (macOS arm64):

| Check | Result |
|---|---|
| `yamllint -s -c .yamllint.yaml` on the 4 YAML files | PASS |
| `actionlint` 1.7.12 (with shellcheck) on both workflows, copied into a temporary `.github/workflows/` layout so the caller's local `uses:` resolves and its inputs are type-checked | PASS. Run by path from `pipelines/`, actionlint can only report that `./.github/workflows/bastion-reusable.yml` does not exist, which is why the script uses the temporary layout. |
| `check-jsonschema` 0.40.0 built-in `vendor.github-workflows`, `vendor.gitlab-ci`, `vendor.azure-pipelines` (`--regex-variant python`: the bundled Azure schema has patterns the default engine cannot compile) | PASS (all three). The Azure schema types `timeoutInMinutes`, `fetchDepth` and `persistCredentials` as strings, so they are quoted. |
| `shellcheck` on `scripts/*.sh` and `validate.sh` | PASS |
| `--jenkins`: declarative linter (`POST /pipeline-model-converter/validate`) of Jenkins 2.580.3 LTS in a throwaway container with `pipeline-model-definition`, `docker-workflow`, `credentials-binding` | PASS ("Jenkinsfile successfully validated."); a deliberately broken stage section is rejected, so the check is real |
| `scripts/install-ferrum-bastion.sh` with a locally built fake `.tar.gz` (`BASTION_LOCAL_ASSET`) | installs on matching sha256; refuses a mismatched sha256, an empty version, and a non-plain asset name (exit 1 each) |
| `scripts/bastion-plan.sh` / `bastion-deploy.sh` against a stub `ferrum-bastion` | plan JSON and Markdown summary written; deploy + verify run when the fresh plan equals the approved one; deploy refused with a diff when it differs |

Not tested: any run on the real CI platforms (no GitHub/GitLab/Azure DevOps/Jenkins project was
created or modified), OIDC exchanges with real clouds, and the real `ferrum-bastion` CLI (not yet
released). A successful lint is not a deployment test (CLAUDE.md, ADR-0009).
