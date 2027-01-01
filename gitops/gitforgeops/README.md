# GitForgeOps bootstrap

`bootstrap.sh` prepares a GitHub repository for
[Ferrum GitForgeOps](https://github.com/ferrum-edge/ferrum-edge-git-forge-ops) v1.7.0. That repository is how
gateway resources are managed for a Bastion-deployed Ferrum Edge.

By default the script **only prints a plan**. It changes nothing and makes no network call. Acting needs
both `--execute` and `--i-understand-this-modifies-github`; either flag alone is refused with exit 3.

## Ownership boundary (ADR-0005)

| | Owner | What that means |
|---|---|---|
| Infrastructure and application deployment: clusters, VMs, Compose projects, the Edge/Foundry/Nexus deployments, databases, TLS material, secrets in the target's store | **Ferrum Bastion** | Created, changed and destroyed only by `ferrum-bastion` (only `managed` resources; render contract section 7). |
| Gateway resources: **Proxy, Consumer, Upstream, PluginConfig** | **GitForgeOps**, or the customer | Declared under `resources/<namespace>/` in the GitForgeOps repository and applied by its workflows through the Edge admin API. Bastion **never** writes them, through the admin API or any other way. A file-mode resources document is customer content that Bastion only mounts (`products.edge.configFile`). |
| Rows GitForgeOps has applied | GitForgeOps `.state/<env>.json` ledger | The ledger is what GitForgeOps may change or delete. It is committed only by CI (the state-writer App). |
| Rows other writers create in the same namespace (Ferrum Nexus, Foundry users, people) | Those writers | GitForgeOps leaves them alone **only in `shared` mode**. |

This script only prepares the GitForgeOps repository and its GitHub settings. It never calls a gateway, never
writes a gateway resource, and never reads or prints a secret value.

The `provisioned-by=ferrum-edge-git-forge-ops` label on gateway rows is attribution only. It does not decide
ownership; the `.state` ledger does (catalog/products/gitforgeops.yaml `ownership`).

### Why `shared` whenever Ferrum Nexus shares the namespace

GitForgeOps ownership modes (GitForgeOps `README.md` "Ownership modes"):

- **shared** (GitForgeOps default): adds, changes and deletes only what the repository declared and its ledger
  records. Rows it never applied are left alone and shown in review.
- **exclusive**: makes the repository authoritative for the listed namespaces. **Every row it did not declare
  is deleted on apply**, subject to `large_prune_threshold_percent`.

Ferrum Nexus publishes proxies and consumers through the Edge admin API, into the namespace the serving Edge
uses. Its `FERRUM_NAMESPACE` must equal Edge's active namespace (Nexus `docs/operations.md`). An exclusive
apply would therefore delete every Nexus-published API and consumer. Nexus's own operations guide ("Sharing
the namespace with GitForgeOps") and ADR-0005 require `ownership.mode: shared` with
`apply_strategy: incremental`. Bastion's validator refuses the combination (BST-3020, `cli/src/validate.rs`).

The script applies the same rule:

| Nexus in the namespace | `--ownership-mode` | Result |
|---|---|---|
| yes (`--nexus-shares-namespace yes`, or `--stack` with Nexus enabled by the profile, `spec.products` or any environment's `overrides`) | unset or `shared` | `shared` |
| yes | `exclusive` | **refused**, exit 3 |
| not stated (no `--stack`, no `--nexus-shares-namespace`) | unset or `shared` | `shared` (assumed shared, the safe answer) |
| not stated | `exclusive` | **refused**, exit 3 |
| no (`--nexus-shares-namespace no`, or a stack without Nexus) | `exclusive` | `exclusive`, with `namespaces: [<namespace>]` |

Even without Nexus, GitForgeOps advises starting an adopted namespace in `shared` and switching to
`exclusive` only after a clean apply (GitForgeOps `README.md` "Adopting an existing gateway").

## Usage

```bash
gitops/gitforgeops/bootstrap.sh --owner acme-platform --repo acme-gateway-config \
  --environments staging,production \
  --gateway-url staging=https://admin.staging.acme.example:9443 \
  --gateway-url production=https://admin.acme.example:9443 \
  --reviewer second-maintainer --state-writer-app-id 123456

# owner/repo/environments/ownership from the stack; also write and validate the planned files
BASTION_PYTHON=/path/to/python-with-pyyaml gitops/gitforgeops/bootstrap.sh --stack ferrum-stack.yaml \
  --gateway-url https://admin.acme.example:9443 --out ./gfo-plan --validate-config
```

| Option | Meaning |
|---|---|
| `--owner`, `--repo` | New repository `OWNER/NAME`. It must not exist; the script never adopts an existing one. |
| `--environments E1,E2` | GitForgeOps environments, which are also the GitHub Environment names. Rules from GitForgeOps `src/config/repo_config.rs`: pattern `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`; no `-monitor` suffix; not `release` or `settings-audit` in any case. Duplicates that differ only in case are refused, because GitHub compares names case-insensitively. |
| `--gateway-url [ENV=]URL` | Edge **admin API** base URL per environment (`FERRUM_GATEWAY_URL`). Must be `https://` with no credentials, query or fragment. One URL without `ENV=` applies to every environment. |
| `--visibility private\|internal\|public` | Default `private`. GitHub Environments on private repositories need Pro, Team or Enterprise; required reviewers on them need Enterprise (GitForgeOps `docs/quickstart.md` section 0). |
| `--namespace NS` | Edge namespace the repository manages, one for all environments. Default: `products.edge.namespace` of `--stack`, otherwise `ferrum`. Used for overlay directories and for `ownership.namespaces` in exclusive mode. When a requested environment overrides it in the stack (also through `inherits`), the script stops with exit 2, unless `--namespace` gives the one that all requested environments are deployed with. |
| `--ownership-mode`, `--nexus-shares-namespace` | See the table above. |
| `--stack FILE` | Reads `products.gitforgeops.repository.{owner,name,visibility}`, `.ownershipMode`, `.environments`, and, over profile defaults, `spec.products` and `environments[].overrides`, `products.edge.namespace` and Nexus enablement. A flag that contradicts the stack is refused, and so are a stack whose `spec.suite` pins another GitForgeOps release than this script and one in which the namespace variable of an instance fleet (`ferrum_namespace` of `aws-vm-fleet`, `namespace` of `azure-vmss-fleet` and `gcp-mig-fleet`; unset, it is `ferrum`) differs from the Edge namespace of its environment. Needs Python with PyYAML (`BASTION_PYTHON`, default `python3`). |
| `--reviewer LOGIN`, `--reviewer-team ORG/SLUG` | Required environment reviewers, passed to `bootstrap_repo_settings.py`. Upstream sets `prevent_self_review: true`, so this must be a second person. |
| `--state-writer-app-id N` | The state-writer App (step 2). Required for `--execute`. |
| `--out DIR` | Also write the planned `.gitforgeops/config.yaml`, `overlays/<env>/<ns>/proxies/.gitkeep` and an empty `resources/<ns>/` into `DIR` (new or empty). |
| `--validate-config` | Validate the planned layout with the pinned GitForgeOps image (needs `--out` in a directory Docker can mount). |
| `--workdir DIR` | `--execute` only: where the repository copy is built. Default `./gitforgeops-bootstrap-<repo>`. |
| `--dry-run` | The default. |
| `--execute --i-understand-this-modifies-github` | Act; see below. |

Exit codes: `0` plan printed (and validated) or execute finished · `2` usage or invalid input · `3` refused
(ownership conflict, a stack whose suite pins another GitForgeOps release, or one of the two execute flags without the other) · `4` the configuration failed
upstream validation · `5` an execute step failed · `8` prerequisite missing.

## What the plan contains

1. **Copy at the release commit** (GitForgeOps `release/README.md`, "Adopt the immutable source/template revision"): `git clone --no-checkout`, check
   that `v1.7.0` resolves to `93240bf4239da0b1ea4fc7a404f34948dd6af1d1`, `git archive` that commit into a new
   tree, `git init`, `gh repo create OWNER/REPO --<visibility> --source . --push`, then
   `template_update.py detect-baseline --write`.
   - `gh repo create --template` (the "Use this template" button) is deliberately **not** used. GitHub copies
     the template's current default branch, which may be ahead of the release. Upstream requires the copy to
     start at the verified commit.
2. **State-writer GitHub App**: manual. Give it Contents read and write as its only write permission, no
   webhook, and access to this repository only. `gh variable set GITFORGEOPS_STATE_APP_ID …` is shown;
   step 3 also sets it.
3. **Settings baseline**: `python3 .github/scripts/bootstrap_repo_settings.py --repo O/R --state-writer-app-id N
   --environment E … --reviewer L …`, first as a plan, then with `--apply`. The arguments follow its argparse
   in v1.0.1, lines 1766-1815. Confirm that the applied plan lists `CREATE|UPDATE|UNCHANGED environment <E>`
   for every environment. An organization owner must add the trusted-workflows ruleset by hand
   (GitForgeOps `docs/github-launch-controls.md` section 2a).
4. **`.gitforgeops/config.yaml`** (below) plus `overlays/<env>/<ns>/proxies/.gitkeep`, committed on branch
   `gitforgeops/bootstrap-config` and opened as a pull request. Do **not** merge it before step 5: merging
   starts `apply-on-merge.yml`.
5. **Environment secret names**, never values (`ENVIRONMENT_SECRETS` in `bootstrap_repo_settings.py`, GitForgeOps
   `docs/reference.md` "GitHub Environment secrets"):
   - Per environment: `FERRUM_GATEWAY_URL`, `FERRUM_ADMIN_JWT_SECRET`, `GITFORGEOPS_STATE_APP_PRIVATE_KEY`,
     `FERRUM_ADMIN_JWT_VIEWER_SECRET` (drift check), `FERRUM_GH_PROVISIONER_TOKEN` (credential broker).
   - Optional, but must equal the gateway when set: `FERRUM_ADMIN_JWT_ISSUER`, `FERRUM_ADMIN_JWT_ROLE`,
     `FERRUM_ADMIN_JWT_AUDIENCE`, `FERRUM_ADMIN_JWT_TTL_SECS`, `FERRUM_GATEWAY_CA_CERT`,
     `FERRUM_GATEWAY_CLIENT_CERT` with `FERRUM_GATEWAY_CLIENT_KEY`, and `FERRUM_VERIFY_BASE_URL`.
   - `SETTINGS_AUDIT_TOKEN` goes in the `settings-audit` environment.
   - Never set `FERRUM_CREDS_BUNDLE[_N]`; the broker writes it.
   - Every command is `gh secret set NAME --repo O/R --env E`, which prompts for the value or reads stdin, so no
     value appears in argv.
6. **Local checks**: `gitforgeops envs --format json`, then `gitforgeops --env E validate` and
   `gitforgeops --env E plan`.

Generated configuration (two environments, Nexus present or not stated):

```yaml
version: 1

environments:
  staging:
    overlay: staging
    apply_strategy: incremental
    ownership:
      mode: shared
  production:
    overlay: production
    apply_strategy: incremental
    ownership:
      mode: shared

default_environment: staging
```

The file also carries a header comment saying why the mode was chosen. It never contains a URL, a secret name
or a credential (GitForgeOps quickstart step 4).

## Validation of the generated config

**GitForgeOps has no JSON schema for `.gitforgeops/config.yaml`.** Its only schema,
`contracts/ferrum-contracts/schemas/gitforgeops-resource/v1.schema.json`, is for resource files. The
authority is the parser in `src/config/repo_config.rs`, which is strict: an unknown key fails with
`unknown field … expected one of overlay, live_review, namespace_filter, apply_strategy, ownership, monitoring,
promotion`. The script therefore validates against the real parser.

`--validate-config` runs the pinned image
`docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:cefa22ad…` with `--network none`, read-only, as your
uid. It runs `gitforgeops envs --format json` (which must list exactly the requested environments) and then
`gitforgeops --env E validate` for each environment.

The test suite also feeds the file to upstream `bootstrap_repo_settings.py`'s own line reader. That reader
discovers environments for the settings baseline, and it must see the same names. The suite then validates
the config inside the full template tree of the release, including the template's `resources/ferrum/` example files.

## `--execute` (implemented, deliberately untested)

With both flags, after a read-only pre-flight (`gh auth status`; `gh api repos/O/R` must answer 404), it runs
the `[run]` steps of the plan in this order:

1. Copy at the release commit.
2. Validate the configuration against that tree. This happens before anything is created on GitHub.
3. Create the repository.
4. Run `bootstrap_repo_settings.py`: plan, then `--apply`, then check every environment line.
5. Set `FERRUM_GATEWAY_URL` per environment through stdin.
6. Push the configuration branch and open the pull request.

It requires `--state-writer-app-id`, at least one reviewer, and `git tar gh python3 docker`.

Every command of a step must succeed: the first failure (for example `detect-baseline --write` or the
settings plan) stops the run with exit 5 before any later settings write, secret, push or pull request.

These stay manual: installing the App on the new repository, every other secret, the organization ruleset,
and merging the pull request.

**This path has never been run against GitHub.** By instruction, nothing in this repository's tests creates
repositories or changes GitHub settings; the test suite runs it only with stubbed `gh git docker python3 tar`
(T8) to check that a failing step exits 5. Treat the first use as a supervised run, ideally against a
throwaway repository.

## Bastion stack ↔ GitForgeOps checklist

- `FERRUM_ADMIN_JWT_SECRET` must be the Edge admin signing secret, which Bastion takes from
  `spec.secrets.edgeAdminJwt`. Nexus and Foundry hold the same key, so any of them can mint tokens for any
  role.
- If the stack sets `products.edge.admin.jwtAudience`, set `FERRUM_ADMIN_JWT_AUDIENCE` to the same value.
- `FERRUM_GATEWAY_URL` must be the Edge admin API over `https://`:
  - set `products.edge.admin.tls`;
  - keep `products.edge.admin.readOnly` false;
  - `products.edge.admin.allowedCidrs` must admit the runners that execute the GitForgeOps workflows.
- GitForgeOps' drift check needs the gateway's distinct viewer key (Edge
  `FERRUM_ADMIN_JWT_VIEWER_SECRET`). Declare it in the stack as `spec.secrets.edgeAdminJwtViewer`, a secret
  reference like the others. It must differ from `edgeAdminJwt` and `edgeCpDpJwt` (BST-3045), and Bastion
  delivers it to Edge on Compose, Kubernetes and VM targets. Put the same value into the repository's
  `FERRUM_ADMIN_JWT_VIEWER_SECRET` environment secret. It is optional and never generated unless declared:
  without it, Edge has no viewer key and the scheduled drift check fails authentication.
- File-mode Edge (`products.edge.mode: file`): GitForgeOps `apply` in a file-mode environment writes
  `assembled/<env>.yaml` but does not deploy it, and needs `live_review: false`. This script generates api-mode
  environments only. Delivering an assembled file to `products.edge.configFile` is the customer's step.

## Tests

`gitops/gitforgeops/tests/run.sh --gfo-checkout <ferrum-edge-git-forge-ops checkout at v1.7.0>` runs dry runs,
plus `--execute` with stubbed tools only (T8). Results: [tests/RESULTS.md](tests/RESULTS.md).
