# ferrum-bastion CLI

`ferrum-bastion` validates a `ferrum-stack.yaml`, renders the parameter files of the native bundles
in this repository (Docker Compose, Helm, Ansible, OpenTofu/Terraform) and runs those tools. The
bundles are embedded at build time; rendered output is usable without Bastion (ADR-0001). The
contract between the CLI and the bundles is `docs/architecture/render-contract.md`.

```bash
cargo build --release --locked          # target/release/ferrum-bastion
ferrum-bastion init --profile local --target compose
ferrum-bastion validate && ferrum-bastion lock
ferrum-bastion deploy --env dev
```

## Global options

| Option | Meaning |
|---|---|
| `--stack <PATH>` | stack file (default `ferrum-stack.yaml`; [every field](../docs/stack-file.md)) |
| `-e, --env <ENV>` | environment to act on (required by environment commands; BST-1020) |
| `--target <NAME>` | restrict to these targets (repeatable; unknown name BST-1021) |
| `-o, --output human\|json` | output format |
| `--non-interactive` | never prompt; implied when stdin is not a terminal or `CI` is set |
| `--state-dir <DIR>` | state directory (default `.bastion/` next to the stack file) |
| `--timeout <SECS>` | timeout of every external command and of Helm/Compose waits, at least 10 (less is a usage error, exit 2). Given, it is used as is, OpenTofu/Terraform and `build nexus` included, and wins over the environment's `rollout.healthTimeoutSeconds`. Omitted, the timeout is `rollout.healthTimeoutSeconds` or 600, OpenTofu/Terraform commands get at least 1800 (provider operations outlast 600) and `build nexus` 3600. Helm and Compose get it as their own `--timeout` / `--wait-timeout`, and the process another 30 s (Helm) or 60 s (`compose up`) so the tool can report its own timeout; short fixed-duration probes and the Anvil acceptance run (3600 s, plus the duration of a load test) keep their own limits; a VM target's `site.yml` run, which rolls its hosts one at a time, gets it once per host. Each command runs in its own process group, killed as a whole on timeout. Ctrl-C (or SIGTERM, or SIGHUP when the terminal closes) is forwarded to the running command's group as SIGINT, exactly once, and the run stops with BST-6005 once that command exits (at most 60 s later, then it is killed). A second one kills the command and exits with status 130 at once. Tools run without a terminal and cannot prompt (see "Tools never prompt" below) |
| `--max-parallel <N>` | targets deployed concurrently within a wave (default `rollout.maxParallel` or 4) |
| `-v, --verbose` | print each external command line to stderr (argv only; secret values never reach argv) |

Global options go before or after the command. `--stack`, `--env` and `--target` given on both sides
are a usage error (exit 2): only the later ones would count.

## Commands

| Command | What it does |
|---|---|
| `init [--profile P] [--name N] [--org O] [--target compose\|kubernetes\|vm]` | writes a commented starter stack on the current suite (the newest stable, supported suite release) and, only when the profile runs Edge in file mode, `gateway/resources.yaml` (an existing one is kept); refuses to overwrite the stack (BST-8001). In the other modes Edge reads its resources from the database: create them through the admin API or GitForgeOps |
| `validate` | JSON Schema, precedence merge (catalog < profile < spec < environment < target) and semantic rules; exit 2 on errors |
| `lock [--check]` | writes `ferrum-stack.lock` (sorted JSON: suite, `suiteCatalogSha256` of that suite's catalog facts, image digests (third-party ones as the suite pins them), binary sha256, chart tree sha256, normalized-spec sha256); `--check` exits 3 when missing or stale. A suite change must follow the new suite's `upgradeFrom` (BST-2004) and never go back (BST-2005), and a suite that moves Nexus needs a Nexus image built from the new commit (BST-2006); the lock is then left untouched. Reports a newer current suite (`newerSuite` in JSON) without changing the stack ([upgrading](../docs/guides/upgrading.md)) |
| `render --env E [--out DIR] [--update-lock]` | writes `rendered/<stack>/<env>/<target>/` (bundle copy + parameter files + `bastion.render.json`); refuses a directory Bastion did not write (BST-4101) |
| `plan --env E` | ordered steps with `id, target, action, tool, command, dependsOn, ownership, destructive` and waves, with the diagnostics `render` shows for the same targets |
| `provision --env E [--yes] [--allow-destroy]` | managed infrastructure: `tofu init`, `plan -out=<file>` (in the deployed infrastructure directory), confirmation, the saved plan's owner check (`tofu show -json`; another stack's, environment's or target's state is refused, BST-5204/5205), `apply` of that saved plan; outputs saved for deploy/verify. Protected environments take the confirmation before `init` (BST-5101) and stop after the plan only for one that destroys or replaces resources (BST-5105) |
| `deploy --env E` | per target, in waves: secrets, database, Edge, Foundry, Nexus, verify (see below) |
| `apply --env E [--yes] [--allow-destroy]` | `provision` then `deploy` |
| `status --env E [--summary]` | live state of what was deployed (`compose ps`, `helm list`; VM hosts are listed, not queried) |
| `verify --env E [--allow-load-test]` | health checks of what the last successful run deployed, not of the stack as edited since ([Baseline](#baseline-of-verify-and-drift)) (blueprint fleets: every `gateway_endpoints` entry is probed from this machine); Anvil acceptance when the profile asks for it (Compose and VM targets; on a VM target it tests the first inline host that runs the proxy, or the load balancer of a blueprint fleet. It is reported `skipped` on Kubernetes, where this machine has no route to the in-cluster proxy, on a target that runs only control planes, with `vm.inventoryFile`, from which Bastion takes no proxy address, for a blueprint fleet with `enable_http_listener: false`, which has no plaintext listener to test, when the hosts did not pass `playbook verify.yml`, and when the deployed stack lists the host that runs the proxy more than once with different addresses). With `products.anvil.load.enabled` and `--allow-load-test` a load test follows; it needs `BASTION_ANVIL_OPENAPI`, the path of an OpenAPI document that names real routes, and fails without it. A document that names `servers` for a path or an operation, or has a path that does not start with `/`, is refused before Anvil starts, because its requests could go elsewhere than to the gateway. So is anything but a regular file of at most 32 MiB. Anvil follows redirects of the gateway, also to another host ([load testing](../integrations/anvil/README.md#load-testing)). A target in which no check passed and at least one was skipped is not verified: status `skipped`, `ok: false`, exit 4 |
| `diff --env E` | unified diff between a fresh render and the last deployed render |
| `drift --env E [--fail-on-drift]` | live state against the last successful deployment ([Baseline](#baseline-of-verify-and-drift)), read-only (compose images/services; per Helm release the live values and the release's Deployments/StatefulSets: missing workloads, `spec.replicas`, container images; `tofu plan -detailed-exitcode`); VM hosts are reported `not-checked`. A release is `drifted` when Helm answers `release: not found` or its values differ; when `helm` or `kubectl` fails otherwise, times out or prints something else, it is `not-checked` with the reason. `--fail-on-drift` exits 1 on any `drifted` item and also on any `not-checked` one (fail closed: what could not be read, for example workloads RBAC does not let this machine list, may have drifted), naming them |
| `destroy --env E --confirm E [--allow-protected] [--delete-data]` | removes managed resources only (Compose: `docker compose down --remove-orphans` of the Bastion project, `<stack>_<env>` or `compose.projectName`, only when everything in it carries the ownership labels, BST-5307; Kubernetes: objects carrying this stack environment's ownership labels, under the coordination Lease; anything else is reported `skipped`); data (volumes, PVCs of Bastion-owned releases, a namespace Bastion created and that holds nothing of another owner) only with `--delete-data`. A target with managed infrastructure is destroyed as a whole blueprint, database and disks included, so it also needs `--delete-data` (BST-5203; see Safety rules) |
| `doctor [--env E] [--target T]` | local tools against the catalog minimums (Docker Engine, Compose, Helm, kubectl, Ansible, tofu/terraform, secret-store CLIs the stack uses). A tool the selected environments and targets run is `required` (Ansible not for hosts a blueprint installs, `anvil` not for Kubernetes, a secret-store CLI only for values this machine reads: not for references Edge resolves on a VM); exit 6 when a required tool is missing, its version command fails or does not finish within 20 s, or it does not show a version at or above the minimum. The stack must pass `validate`, and an unknown `--env` or `--target` is an error (BST-1010, BST-1021). Without `--stack`, `--env` and `--target`, and with no `ferrum-stack.yaml` in the current directory, it only lists the tools: nothing is required |
| `inventory [--env E] [--target T]` | environments, targets and rollout waves (the order `plan` shows; targets no wave names come last). With `--target`, only those targets and the environments that have them; an unknown environment or target is an error (BST-1010, BST-1021) |
| `catalog [all\|suites\|products\|profiles\|providers]` | the embedded catalog; suites in numeric order with the current one marked (JSON: `current`, `upgradeFrom`) |
| `history [--env E] [--limit N]` | runs (of every environment without `--env`): finished ones, and as `running` those cut off before they recorded their end |
| `build nexus [--tag T] [--push REPO] [--platform P]` | builds the Nexus image from the catalog-pinned commit (`scripts/build-nexus-image.sh`, git with `GIT_TERMINAL_PROMPT=0`); records the digest. The commit is that of the stack's suite. Only without `--stack` and `--env`, in a directory that has no `ferrum-stack.yaml`, is it the current suite's; a stack that is missing (also with `--env` alone), unreadable or invalid, or an unknown `--env`, stops the command before anything is built or pushed |

Deployment flags shared by `provision`, `deploy` and `apply`: `--update-lock` (never in protected
environments), `--confirm <env>` (protected environments), `--ignore-maintenance-window`,
`--force-unlock` (take over a Kubernetes Lease of a dead run, never one without this stack
environment's ownership labels, BST-5308; `destroy` has no such flag and never takes over a live
Lease), `--resume <run-id>` (skip the succeeded steps of a failed run with the same lock, render
digest (catching edits to external inputs such as `products.edge.configFile`), command
and target selection, BST-5012; a run that succeeded, or that another run of the environment
followed (one cut off included, by its journaled start or the deployment lock it left — refusing
`--resume` on a recovered lock keeps that lock record intact for retries), is not
resumed; the infrastructure planning phase keeps the run `running` on disk rather than persisting
`succeeded` before apply, and infrastructure is planned and gated again unless its apply
succeeded), `--allow-load-test`,
`--allow-experimental` (protected environments: act on experimental components, see Safety
rules; BST-5106). `provision` and `apply` also take `--allow-destroy` (protected environments:
apply a saved plan that destroys or replaces resources, or whose summary cannot be read; BST-5105).

Not offered yet, by design: `upgrade`, `rollback`, `backup`, `restore`, `migrate`, `adopt`, `scale`
(clap rejects them with exit 2).

### What `deploy` runs per target type

- **compose**: writes the 0600 env files in `<state>/secrets/<stack>/<env>/`, then
  `docker compose --project-name <stack>_<env> --project-directory <dir> --env-file <dir>/bastion.env up -d --wait --remove-orphans --wait-timeout <timeout>`;
  verify reads `compose ps` health. HTTP/3 selects `COMPOSE_FILE=compose.yaml:compose.http3.yaml`.
  Only `bastion.env` configures Compose: no `COMPOSE_*` variable of Bastion's own environment
  (`COMPOSE_FILE`, `COMPOSE_PROFILES`, `COMPOSE_PATH_SEPARATOR`, ...) reaches `docker compose`,
  because Compose ranks them above the env file and would load another model than the one the
  ownership check read (see Safety rules).
- **kubernetes**: every `kubectl`/`helm` call names `--context`/`--kube-context`. helm reaches
  the cluster, namespace and release records kubectl does: no `HELM_KUBE*` variable of
  Bastion's own environment (`HELM_KUBEAPISERVER`, `HELM_KUBETOKEN`, `HELM_KUBECONTEXT`,
  `HELM_KUBECAFILE`, ...) reaches it, nor `HELM_NAMESPACE`, `HELM_DRIVER` or
  `HELM_DRIVER_SQL_CONNECTION_STRING`, because helm would follow them where the cluster identity
  and ownership checks, which read with kubectl, do not (other `HELM_*` settings, such as
  `HELM_CACHE_HOME` or `HELM_REGISTRY_CONFIG`, still do; the rendered standalone `deploy.sh`
  unsets the same Helm variables before running `helm`). First a
  read-only ownership preflight (step `preflight`): the namespace (when Bastion creates it), every
  Helm release of the target, every Secret Bastion manages, the Edge resources ConfigMap, and the
  ExternalSecrets and cert-manager Certificates of `manifests/`; any of them that exists without
  this stack environment's ownership labels refuses the deployment before anything is changed
  (BST-5301, BST-5302, BST-5303, BST-5304, BST-5305). So does a Secret that one of those
  ExternalSecrets or Certificates would write (its `spec.target.name` or `spec.secretName`) when
  it exists, lacks the labels, and its controller did not write it for Bastion's object (an
  owner reference to that ExternalSecret, or cert-manager's `cert-manager.io/certificate-name`
  annotation naming that Certificate): the External Secrets Operator or cert-manager would
  overwrite it (BST-5306; only the Secret's name, labels, ExternalSecret owner names and that
  annotation are read). Each later step checks its objects again (they may appear in between).
  Then the namespace
  (created when absent, updated only when it carries this stack environment's ownership labels,
  otherwise refused, BST-5301), a coordination Lease (`bastion.<stack>.<env>`, see below), Secrets
  (generated-only Secrets with `kubectl create -f -` if absent, others with
  `kubectl apply --server-side -f -`; manifests on stdin, never client-side apply; a same-named
  Secret without the ownership labels is never overwritten or adopted, BST-5303), the objects of
  `manifests/` one by one (checked again as in the preflight, then `kubectl create -f -` when
  absent or `kubectl apply --server-side -f -` when they carry the labels; never a blind apply of
  the files), the file-mode resources ConfigMap `ferrum-edge-resources` (created when absent,
  updated only when it carries the ownership labels; one managed by hand or by GitForgeOps is
  never overwritten or adopted, BST-5304), then
  `helm upgrade --install --labels <ownership labels> --wait --timeout` in
  contract order (`ferrum-postgres`, `ferrum-edge` or `ferrum-cp`/`ferrum-dp`, `ferrum-foundry`,
  `ferrum-nexus`). A same-named release without those labels is refused (BST-5302: adopting
  existing releases is not implemented). Verify runs inside the pods (`ferrum-edge health`,
  Foundry `/api/health/ready`, Nexus `/api/health`) plus `helm status` of `ferrum-postgres`.
- **vm**: before any mutation, `deploy` runs read-only `playbooks/identify.yml` to verify every
  targeted host's machine identity (`host_id`) against `DeploymentRecord.vmHostIds` and durably
  persist resolved `vmHostIds` before `ansible-playbook -i inventory.yml --ssh-extra-args='-o BatchMode=yes' playbooks/site.yml`
  runs (see "Tools never prompt"); secrets reach Ansible only as
  `BASTION_SECRET_<NAME>` variables in its environment; verify runs `playbooks/verify.yml`.
  Inherited Ansible task and host filters (`ANSIBLE_RUN_TAGS`, `ANSIBLE_SKIP_TAGS`,
  `ANSIBLE_LIMIT`, `ANSIBLE_CHECK`) are stripped from child `ansible-playbook` runs. For external
  inventories (`vm.inventoryFile`), `deploy` resolves eligible Ferrum hosts with
  `ansible-inventory --list`, persists them into `DeploymentRecord.vmHosts` before invoking
  `identify.yml`/`site.yml`, and pins `ansible-playbook` with `--limit <resolved>` plus explicit
  `bastion_allowed_hosts` / `bastion_expected_host_ids` playbook assertions so a dynamic inventory
  update or group-name collision can never mutate an unrecorded host or an unexpectedly rebuilt VM.
  `identify.yml`, `site.yml`, `verify.yml` and `remove.yml` all assert that at least one Ferrum
  group has a host and emit an untagged `BASTION_PLAYBOOK_COMPLETE` marker with each host's machine
  identity (`host_id`) per converged host; the CLI verifies both that marker (including recorded
  `vmHostIds`) and `PLAY RECAP` (`ok > 0`, `failed=0`, `unreachable=0`), records converged VM
  hostnames and machine identities in `DeploymentRecord`, and requires `verify` (BST-7001) and
  `destroy` (BST-6015, which skips managed-infrastructure teardown) to cover every recorded host
  and match its recorded machine identity before mutating hosts (including verifying that `site.yml`
  completes on every identified host, never a subset). On `destroy`, Bastion refreshes any
  preserved legacy `playbooks/` and `roles/` from the embedded bundle while keeping the deployed
  `inventory.yml`, `group_vars/`, `host_vars/`, and `bastion.env`, pins `remove.yml` to the
  target's authorized host set via `--limit` and `bastion_allowed_hosts`, and rejects unexpected
  host completion markers. To decommission a host removed from the stack/inventory, pass
  `--retire-vm-host <host>` (repeatable) to `deploy`, `apply`, or `destroy` (BST-5014 refuses
  retiring any host still present in inline `vm.hosts` or external inventory; on `destroy`,
  retiring dead inline hosts pins `remove.yml` to the remaining hosts via `--limit` and
  `bastion_allowed_hosts`, and if every recorded host is explicitly retired, `destroy` persists
  `vmHostsRetired: true` in `DeploymentRecord` on a data-keeping destroy (preserved across
  subsequent `provision` runs until a VM deployment records new hosts) so follow-up destroys keep
  that empty host set authoritative, refusing any unrecorded host appearing in an external
  inventory with BST-6015 and skipping `remove.yml` cleanly only when no active hosts remain so
  managed infrastructure can still be torn down; removing inline `vm.hosts` on a previously
  deployed VM target with managed infrastructure is refused with BST-6015 until every recorded host
  is retired). To adopt a VM rebuilt in place under the same
  inventory alias, pass `--accept-vm-host-id <host>` (repeatable) to `deploy`, `apply`, or
  `destroy` (previous `vmHostIds` stay intact until `identify.yml` succeeds, and a data-keeping
  `destroy` retains the observed replacement `host_id`). On each host, `bastion.json` accumulates
  the Ferrum product roles installed by Bastion across redeploys, and `remove.yml` refuses removal
  if the current inventory omits any recorded product role.
  A vm target with managed infrastructure and no hosts is *blueprint-installed*: the blueprint
  creates the instances and installs Edge; Bastion provisions it and skips Ansible (BST-3073).
  The blueprint's Edge mode variable (`edge_mode` on aws-vm-fleet, `mode` on azure-vmss-fleet
  and gcp-mig-fleet) is set from `products.edge.mode` (`cp-dp` becomes `dp` on a `data-plane`
  target; a conflicting `infrastructure.variables` value is BST-3021) and, in file mode,
  `resources_yaml` is the content of `products.edge.configFile` (setting it in
  `infrastructure.variables` too is BST-3019). Verify probes every `gateway_endpoints` entry from
  this machine: an HTTP(S) request for `http`/`https` (any complete HTTP response passes; the
  certificate is not checked), a TCP connect for other TCP endpoints.
- **infrastructure** (`provision`): `tofu`/`terraform` with `-input=false`, an explicit workspace
  and the rendered `bastion.auto.tfvars.json` / `backend.tf`.

A check that cannot run from this machine is reported as `skipped` with the reason; it neither
passes nor fails the verification: Anvil against a ClusterIP Service, UDP (HTTP/3) endpoints (no
QUIC client), and endpoints that do not answer behind an internal load balancer (aws-vm-fleet
`lb_internal`, default true; azure-vmss-fleet `load_balancer_type: internal`). An endpoint that
does not answer otherwise fails. A target in which no check passed and at least one was skipped
(for example a fleet whose every endpoint is behind an internal load balancer) is **not
verified**, never `ok`: `verify` reports it `skipped` (`ok: false`, `status: skipped`, the reason in
`unverified[]`, a `SKIP ... verification` line) and exits 4; in `deploy`/`apply` its verify step is
`skipped` (logged `SKIPPED`), the run is `partial` (exit 4, never `succeeded`, so it does not count
for promotion), and with `rollout.haltOnFailure` later waves do not start. Verify from inside the
network, or resume the run there.

### Baseline of `verify` and `drift`

`verify` and `drift` check the last successful deployment of each target: its services, releases,
hosts, cluster and images. An edit of the stack changes neither until it is deployed (`diff` shows
it). Only the Anvil acceptance settings come from the stack as it is now: they say how to check, not
what is deployed.

A `provision`, `deploy` or `apply` replaces the baseline of each target whose steps in it all
succeeded, or were skipped as not verified. That holds per target: a run that is `partial` or
`failed` because of other targets, or only because this one could not be verified, still advances it;
a target with a failed or pending step keeps its earlier baseline. `runId` therefore names the last
run that **deployed** the target, not one that found it healthy. `deploy` replaces the application
part and `provision` the infrastructure part; the other part stays as it was. The baseline holds the
files the run used, with the cluster, Docker daemon, hosts and `gateway_endpoints` it deployed to:
what a later run that failed added or replaced is not expected.

Both commands read the deployment record again after inspecting a target, and discard its results
when a run started or ended in the meantime.

Both reports list the baselines in `targets[]`:

| Field | Meaning |
|---|---|
| `name` | the target |
| `inStack` | `false`: the stack no longer has the target, but it was not destroyed. It is checked as it was deployed, unless `--target` selects others |
| `baseline` | `available`, `not-deployed` (no run succeeded yet) or `unavailable` (what was deployed cannot be established) |
| `runId` | with `available`: the last run that deployed the target successfully (or only provisioned it); not a statement that it was verified |
| `reason` | with `not-deployed` and `unavailable`: why |
| `pendingRun` | a later run that has not succeeded for the target; live state may be partly its work |

| Situation | `verify` | `drift` |
|---|---|---|
| `not-deployed`, or only the infrastructure was provisioned | check `deployed` with `ok: false`; `failed`, exit 1 | item `deployment`, `not-checked` |
| `unavailable`: the baseline or the deployment record is missing, unreadable, changed since, of another run than the other (restored, or a run was cut off), of another stack, environment or target, or written by another version; the kube context or Docker client now selects another cluster or daemon than was deployed to, or one whose identity cannot be read (as in `deploy`, BST-5207; the reason has the recorded one, and nothing is inspected there); or another run changed the deployment during the inspection | check `baseline` with `skipped: true` and an entry in `unverified[]`; `skipped`, exit 4 (1 when another target failed) | item `baseline`, `not-checked` |
| A later run that did not succeed replaced or changed the infrastructure files | as deployed | item `infrastructure`, `not-checked` |
| The target may have infrastructure, but what was provisioned is not known (its part of the baseline was lost) | as deployed; a fleet the blueprint installs: check `baseline`, `skipped`, exit 4 | item `infrastructure`, `not-checked` |
| Nothing was deployed from this state directory | `Error` BST-7002, exit 1 | the same |
| The state directory cannot be read | `Error` BST-9001, exit 1 | the same |
| The stack no longer has the environment or the selected target | `Error` BST-1010 or BST-1021, exit 2; the hint names what is still recorded | the same |

A target without a usable baseline is never reported in sync, and `--fail-on-drift` fails on it.
The next successful `deploy` or `apply` writes a new baseline; for the infrastructure part it takes a
`provision` or `apply`. A `provision` alone does not bring back an application part that was lost.

**Limit.** The cluster or daemon is compared only when the run that deployed the target could record
its identity. An account that may not read the `kube-system` namespace records no `clusterUid`, and
Docker may give no daemon ID. Such a target is checked in whatever its kube context or the Docker
client selects now: if that was repointed, `verify` and `drift` inspect the wrong place without
saying so. Deploy with an account that may `get` that namespace to have it compared.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | runtime or tool failure, including a deployment lock or Kubernetes Lease held by another run or unreadable (BST-5001, BST-5002, BST-5003), a run record that could not be saved (BST-5015: the run stops, nothing further starts) and a single interrupt (BST-6005), whatever succeeded before |
| 2 | usage or validation error |
| 3 | compatibility error (catalog, suite, lockfile missing or stale) |
| 4 | partial failure (some targets succeeded, some failed; 1 when the run was interrupted), or not verified: nothing failed but a target could not be verified from this machine (no check passed, at least one `skipped`) |
| 5 | safety policy refused or approval required (protected environment, maintenance window, promotion, destructive confirmation) |
| 6 | missing dependency (docker, helm, kubectl, ansible-playbook, tofu, a secret-store CLI, or a bundle not embedded in this build) |
| 130 | interrupted twice: the running tool was killed without waiting (a Kubernetes Lease may stay until it expires); a single Ctrl-C, SIGTERM or SIGHUP stops cleanly with exit 1 (BST-6005) |

## JSON output

With `-o json` a command that starts prints exactly one JSON object to stdout with
`"apiVersion": "bastion.ferrumedge.com/v1alpha1"` and a `kind`; progress goes to stderr. A nonzero
exit does not always mean `kind: Error`:

| What happened | Exit | stdout |
|---|---|---|
| The command line is wrong (unknown command or option, invalid value such as `--timeout 1`, no command) | 2 | empty; the message is text on stderr |
| The command could not run or complete (stack not readable, unknown environment, stale lock, refused by policy, interrupted; but see `DeploymentRun` below) | 1, 2, 3, 5 or 6 | `Error`, with the same number in `exit` |
| The command completed and reports a problem | see below | the command's own report |
| The process was killed (second interrupt, or a signal it cannot handle) | 130, or the signal's | empty |

`--help` and `--version` print text and exit 0, with `-o json` too.

These reports come with a nonzero exit. Every other report means exit 0 (`diff` with changes and
`drift` without `--fail-on-drift` included):

| Report | Nonzero exit |
|---|---|
| `ValidationReport` with `valid: false` | 2, 3 or 5, by the category of the errors. A file that cannot be read or is not YAML, and an unknown `--env`, give `Error` |
| `InitResult` with `ready: false` | as `validate` would exit |
| `LockResult` of `lock --check` with `status` `missing` or `stale` | 3 |
| `DeploymentRun` with `code` `BST-6005`: interrupted once its steps had begun, whatever its `status` (`partial` when a target had succeeded) | 1 |
| `DeploymentRun` with `status` `partial`, not interrupted | 4 |
| `DeploymentRun` with `status` `failed` or `halted`, not interrupted | the exit of the first failed step (1 when it has none of its own). A refusal before the first step gives `Error` |
| `VerifyReport` with `status` `failed`; `skipped` | 1; 4 |
| `DriftReport` with `--fail-on-drift`, when `drifted` is `true` or `notChecked` is above 0 (0 when everything was checked and is in sync) | 1 |
| `DestroyResult` with `status` `partial`; `failed` | 4; 1 |
| `DoctorReport` with `ok: false` | 6 |

So check the exit status first, then whether there is output, then its `kind`:

```bash
code=0
out=$(ferrum-bastion verify --env staging -o json) || code=$?
if [ "$code" -eq 0 ]; then
  echo "verified"
elif [ -z "$out" ]; then
  echo "wrong command line, or killed (exit $code): see stderr" >&2
elif [ "$(jq -r .kind <<<"$out")" = Error ]; then
  jq -r '"\(.code): \(.message)"' <<<"$out" >&2
else
  jq -r '.checks[] | select(.ok | not) | "\(.target) \(.name): \(.detail)"' <<<"$out" >&2
fi
exit "$code"
```

| Kind | Command |
|---|---|
| `ValidationReport` | validate (`valid`, `diagnostics[]` with `code`, `severity`, `category`, `message`, `path`, `target`, `hint`) |
| `LockResult` | lock (`status`: with `--check` `current`, `missing` or `stale`, otherwise `unchanged` or `written`) |
| `RenderResult` | render (`lockDigest`, `outDir`, `targets[]` with `dir` and `generated`, `diagnostics`) |
| `Plan` | plan (`diagnostics[]`: the same as a render gives for the selected targets, warnings of the render included) |
| `DeploymentRun` | provision, deploy, apply (`runId`, `status` `succeeded`, `partial`, `failed`, `halted`, or `nothing-to-do` for a provision without managed infrastructure, which starts no run: `runId` is `null`, `targets` and `steps` are empty; `targets[]`, the selected targets; `steps[]` with `status` `succeeded`, `failed`, `skipped` (not verified) or `pending`; `code` `BST-6005` and `message` when it was interrupted: then exit 1, also with `partial`) |
| `StatusReport` | status (`targets[]` with `deployed`; `dataKeptBy`, the destroy run, for a target whose data a destroy without `--delete-data` kept and no deployment has taken up since; `pendingRun`, the run that set out to deploy the target and has not succeeded for it) |
| `VerifyReport` | verify (`ok`, `status` `succeeded`, `failed` or `skipped`, `unverified[]` with `target` and `reason`, `checks[]` with `ok` and, when it could not run, `skipped: true`; `targets[]` with `name`, `inStack`, `baseline`, `runId`, `reason` and `pendingRun`, see [Baseline](#baseline-of-verify-and-drift)) |
| `DiffReport` | diff |
| `DriftReport` | drift (`drifted`, `notChecked` (count), `items[]` with `status` `in-sync`, `drifted` or `not-checked`; `message` when `--fail-on-drift` fails on `not-checked` items; `targets[]` with `name`, `inStack`, `baseline`, `runId`, `reason` and `pendingRun`, see [Baseline](#baseline-of-verify-and-drift)) |
| `DestroyResult` | destroy (`status` `succeeded`, `partial` or `failed`; `actions[]` with `status` `done`, `failed` or `skipped` and a `detail`) |
| `InitResult` | init (`files`: the files this run wrote, so read it instead of assuming `gateway/resources.yaml`; `ready`: whether the starter validates as written; `false` exits non-zero with the errors in `diagnostics`) |
| `DoctorReport` | doctor (`ok`: every required tool passed; `stack`, `null` when there is none; `tools[]` with `required`, `found`, `version`, `minimum`, `ok` and `problem`, why a tool is not `ok`) |
| `Inventory` | inventory (`environments[]` with `targets[]` and `waves[]`, each wave a list of target names) |
| `Catalog` | catalog |
| `History` | history |
| `BuildResult` | build |
| `Error` | any command that could not run or complete, instead of its own kind (`code`, `exit`, `message`, `hint`, `diagnostics`) |

## Secret handling

- The stack holds references only (`generate`, `env`, `file`, `aws`, `azure`, `gcp`, `vault`,
  `sops`, `kubernetes`, `externalSecret`; ADR-0006). Values are resolved at deploy time through
  the backend's own CLI and go only to the target's secret store or a child-process environment:
  compose env files (0600), Kubernetes Secrets via stdin, `BASTION_SECRET_*` variables for
  Ansible. Never to argv, `rendered/`, the lockfile, plans, history, run records or summaries.
- Every resolved value is registered with a redactor (as resolved and trimmed, each also
  base64-encoded; a multi-line value such as a PEM key also registers each of its lines, trimmed,
  of at least 16 characters, except `-----` armor lines, so indented, CRLF or JSON-escaped
  renderings in raw tool output are redacted too); captured tool output is redacted before it is
  cut to its last lines, and every report, error and progress line is redacted again as printed
  (human and JSON).
- `generate` values (and generated TLS material for compose) persist in
  `<state>/secrets/<stack>/<env>/` (directory 0700, files 0600) so redeployments reuse them.
  Generated Kubernetes Secrets are created only if absent and never overwritten; Bastion only
  ever updates or keeps Secrets that carry this stack environment's ownership labels.
- The Edge admin JWT secret is shared by design: Edge `FERRUM_ADMIN_JWT_SECRET` = Foundry
  `FERRUM_JWT_SECRET` = Nexus `FERRUM_ADMIN_JWT_SECRET`. The optional `edgeAdminJwtViewer`
  (`FERRUM_ADMIN_JWT_VIEWER_SECRET`) must differ from it and from `edgeCpDpJwt` (BST-3045).
- Kubernetes data planes never receive the control plane's admin keys: a cp-dp stack with a
  Kubernetes data plane needs `edgeDpAdminJwt` (BST-3040; the `distributed` and `hybrid` profiles
  generate it), the `ferrum-dp` release's `FERRUM_ADMIN_JWT_SECRET`, delivered in its own Secret
  `ferrum-edge-dp-credentials`. It must differ from `edgeAdminJwt`, `edgeCpDpJwt` and
  `edgeAdminJwtViewer` (BST-3045). A namespace that runs only data planes gets neither
  `edgeAdminJwt` nor `edgeAdminJwtViewer`, and data-plane pods mount no admin TLS Secret (their
  admin API listens on loopback only). `destroy` does not need `edgeDpAdminJwt`.
- VM data planes follow the same rule: a cp-dp stack that runs a data plane on Ansible-managed VM
  hosts needs `edgeDpAdminJwt` (BST-3040), from a source a VM can use (not `kubernetes` or
  `externalSecret`, BST-3041; not `generate` in a protected environment, BST-3031). It reaches the
  playbook as `BASTION_SECRET_EDGE_DP_ADMIN_JWT`, or as a native reference in
  `group_vars/ferrum_dp/`; a target that runs data planes only gets neither
  `BASTION_SECRET_EDGE_ADMIN_JWT` nor `BASTION_SECRET_EDGE_ADMIN_JWT_VIEWER`.
- Frontend TLS on compose is passed as inline PEM (`FERRUM_FRONTEND_TLS_CERT_SOURCE` /
  `FERRUM_FRONTEND_TLS_KEY_SOURCE`) in `edge.env`: `generated` creates a self-signed chain for
  localhost, 127.0.0.1 and the bind address; `existing` reads `certFile` and resolves `keyFile`.

## State directory

```text
.bastion/
  secrets/<stack>/<env>/      0700; generated.env, per-service env files, generated TLS (0600)
  locks/<stack>/<env>.lock    deployment lock (OS advisory lock + holder record)
  runs/<run-id>.json          resumable deployment runs (no secret values)
  history/<stack>/<env>.jsonl one JSON object when a run starts changing anything (status
                              `running`, written under the deployment lock) and one when it ends;
                              `history` shows one entry per run (the start of a run cut off)
  deployed/<stack>/<env>/     the rendered output of the last run, successful or not (status, destroy, the infrastructure plan of drift; provision renders only targets with managed infrastructure)
  baseline/<stack>/<env>/<target>/  the render of the last successful run (diff, verify, drift) and
                              `bastion.deployed.json` (0600), the effective stack it came from
                              (secret references, no values), and the SHA-256 of the render's
                              `bastion.render.json`, which has those of its files
  deployments/<stack>/<env>/<target>.json  what this stack environment may have running on the target (deploy, destroy);
                              `baselineDigest`, the SHA-256 of the `bastion.deployed.json` that belongs to it
  outputs/<stack>/<env>/<target>.json   blueprint outputs (`tofu output -json`), no secret values
  reports/<run-id>/<target>/  Anvil acceptance reports
  summaries/<stack>/<env>.md  `status --summary` output
  builds/nexus-<version>.json local Nexus image build records
  run/                        short-lived runtime material, deleted after use
```

Stack and environment names are DNS labels, so the nested paths (like the compose project
`<stack>_<env>` and the Lease `bastion.<stack>.<env>`) never collide: with a `-` separator,
stack `a-b`/env `c` and stack `a`/env `b-c` shared state. State written by earlier versions
under `<stack>-<env>` names is not read; compose projects named `<stack>-<env>` can be kept with
`compose.projectName`.

Kubernetes deployments and destroys additionally hold a cluster-side Lease
`bastion.<stack>.<env>` in the target namespace, taken atomically: `kubectl create -f -` when
absent, `kubectl replace -f -` with the observed `resourceVersion` when expired (or, on deploy,
with `--force-unlock`), so of two concurrent runs exactly one wins. A live Lease of another run,
or a lost race, refuses the run (BST-5002); a Lease that cannot be parsed is never treated as
free (BST-5003). A Lease of that name without this stack environment's ownership labels belongs to
someone else: it is never acquired (expired or not, and with `--force-unlock` too), renewed or
deleted (BST-5308, exit 5), and the run changes nothing. Its duration is `max(300, timeout x (releases + 2))` seconds, and it is renewed
before every later step (and before each removal of a destroy): re-read, then `kubectl replace`
with the observed `resourceVersion` and a new `renewTime`. A Lease this run no longer holds
(another run took it after it expired, or with `--force-unlock`), that is gone, or whose renewal
hits a Conflict stops the run before its next change (BST-5002, "Lease lost"). It is deleted at
the end only when a fresh read shows this run still holds it, and only at that read's
`resourceVersion` (`kubectl delete --raw /apis/coordination.k8s.io/v1/namespaces/<ns>/leases/<name>`
with a `DeleteOptions` precondition on stdin), so a Lease another run took over in between stays
(the delete gets a Conflict). That release runs whenever the
Lease step was attempted (a `kubectl create` that timed out or was interrupted may still have
succeeded), also after an interrupt (with a 30 s timeout), so an interrupted deployment does not
block the next one. A second interrupt exits 130 at once and leaves the Lease until it expires. A namespace that does not exist has nothing to lock or destroy: destroy
reports it `skipped`.

## Tools never prompt

Every tool runs in its own process group, without a terminal: a tool that tried to read one
would be stopped (SIGTTIN) until its timeout, so prompts are turned off and the tool fails at
once instead. `ansible-playbook` gets `--ssh-extra-args='-o BatchMode=yes'`: ssh fails instead
of asking about an unknown host key or a key passphrase (host keys are still checked: add them
to `known_hosts`, and load passphrase-protected keys into `ssh-agent`). It is passed as
`--ssh-extra-args`, not `--ssh-common-args`, because Ansible ranks command-line options below
inventory variables: an inventory `ansible_ssh_common_args` (a ProxyJump, for example) would
replace `--ssh-common-args` entirely and drop BatchMode, while extra args apply together with it.
`ANSIBLE_SSH_EXTRA_ARGS` from the environment is kept in front; only an inventory
`ansible_ssh_extra_args` replaces it. git (`build nexus`, and git under any other tool) runs with
`GIT_TERMINAL_PROMPT=0`: use a credential helper or an SSH agent for private repositories.

## Safety rules

- Destructive operations act only on `managed` resources and need `--confirm <env>` (or an
  interactive confirmation); protected environments also need `--allow-protected` (BST-5201,
  BST-5202). Compose volumes and PVCs go only with `--delete-data`.
- Compose destroy runs `docker compose --project-name <project> down --remove-orphans` (plus
  `--volumes` with `--delete-data`) for the Bastion project (`<stack>_<env>`, or
  `compose.projectName`). Compose selects what to remove by project name, so Bastion first lists
  the project (`docker ps --all --filter label=com.docker.compose.project=<project>`,
  `docker network ls`, `docker volume ls`; names and labels only). Networks and volumes count
  when they carry that project label, when they have no project label and are named
  `<project>_*`, or when their name is one the rendered Compose files resolve to (`name:`, else
  `<project>_<key>`, and `<project>_default`; external ones excluded), whatever project label
  they carry: Compose would use a same-named one it did not create, and `down --volumes` would
  delete it. A Compose file that cannot be read, or a network or volume `name:` that Compose
  would interpolate, fails the check (BST-6013). If any of them lacks this stack
  environment's labels (`com.ferrumedge.bastion.stack`, `.environment`, `.ownership=managed`, and
  matching `.target`, or prior local state evidence for this target on legacy untargeted objects),
  `down` is not run and the target's destroy is `failed` (BST-5307), and so is a listing that
  fails or cannot be parsed (BST-6013). Deploy runs the same check right before
  `docker compose up` (refused with BST-5307, exit 5). The check reads the Compose files that
  `COMPOSE_FILE` in `bastion.env` names, and Compose loads the same ones: Bastion passes no
  `COMPOSE_*` variable of its own environment to the tools it runs (an exported `COMPOSE_FILE`
  would take precedence over the env file and select files the check never read).
- Managed infrastructure (`infrastructure.ownership: managed`) is not gated per database:
  `tofu plan -destroy` and `apply` remove the target's whole blueprint, including any database,
  disks and load balancer, and there is no variant that keeps data. So when a selected target has
  managed infrastructure and `--delete-data` is not given, destroy refuses before any prompt or
  removal (BST-5203, exit 5). Pass `--delete-data` to destroy the blueprint, or `--target` to
  destroy only other targets.
- Before applying a destroy plan, Bastion reads the saved plan (`tofu show -json`, never printed)
  and establishes that the selected state belongs to this stack, environment and target: the
  blueprint's ownership output (`labels` or `tags`: `managed-by`, `bastion-stack`,
  `bastion-environment`, `bastion-target`) must name them, and no resource the plan deletes may
  carry ownership tags of another stack, environment or target (BST-5204). A backend edited to
  point at another target's state is refused this way. A state without that output (an apply that failed early) passes only
  when a deleted resource carries matching tags; otherwise its owner is unknown and nothing is
  destroyed (BST-5205). The refused target's destroy is `failed`. Validation also refuses two
  targets that select the same remote state (BST-3025). The destroy plan file is the run's own
  (`bastion-destroy-<run-id>.tfplan`) and is removed afterwards.
- `provision` and `apply` make the same check of their saved plan before `tofu apply`, since a
  stack file whose backend points at another deployment's state key would otherwise update,
  replace or delete that deployment's resources (two stack files never see each other, so
  BST-3025 cannot catch it): the plan is refused (BST-5204, the target's `infra-apply` step
  `failed`, nothing applied, the saved plan removed) when the state's ownership output, any
  resource it holds, or any resource the plan updates, replaces, deletes or forgets carries
  ownership tags of another stack, environment or target. An empty state (a first provision)
  passes. A non-empty state that carries no ownership at all (no ownership output, no tagged
  resource) passes only when the plan merely creates: every blueprint tags what it creates and
  records the ownership output, so such a state is not established as this target's, and a plan
  that would change its resources is refused (BST-5205).
- Destroy acts on what the stack names now, so it first compares that with what each selected
  target may run: the `identity` (Compose project; kube context and namespace; a VM
  `inventoryFile`; the provider and blueprint of managed infrastructure) in its deployment
  record, `.bastion/deployments/<stack>/<env>/<target>.json`. The record says what this stack
  environment may have running on the target, failed attempts included. `deploy`, `apply` and
  `provision` write it for each target they act on before their first step, with what the run
  may create there: the identity, a Kubernetes target's releases, Secrets, objects and cluster
  (`clusterUid`), added to what earlier runs recorded in the same place. The record is then
  marked `pendingRun` (the run's id). Once every step of the target succeeded (a verification
  without a passing check included) the run writes it again, without `pendingRun` and without
  `dataKeptBy`; `runId` then names that run. A failed or interrupted deployment, at its
  preflight or at any step, leaves the record it wrote before its first step: what it says of
  the last successful deployment (its run and lock) stays, and what the attempt may have created
  is added. `provision` renders and records only the infrastructure part (preserving any deployed
  application files, such as a VM target's `inventory.yml`, and marking a provision-only target
  `infraOnly` so destroying it skips application teardown); `deploy` renders and records only the
  application part (preserving any provisioned `infrastructure/`). Only the parts recorded are
  compared. Both deploy/apply/provision and destroy re-check deployment identity (and destroy
  re-checks deployment evidence) after acquiring the deployment lock. A target without a record in
  a state directory written before attempts were recorded is compared with the `identity` in its
  deployed render's `bastion.render.json`.
  These refuse the destroy before any prompt or removal (BST-5206, exit 5):
  - a difference: restore those values (or check out the stack as deployed), destroy, then
    change them;
  - a deployed render that records none, without a record (written by an older build);
  - when destroying the whole environment, a record or deployed render of a target the stack no
    longer has.

  A record that cannot be read, or that is of another target, stops deploy and destroy (BST-5013). A target destroyed without
  a failed action loses its deployed render (`.bastion/deployed/<stack>/<env>/<target>`), so a
  targeted or partial destroy leaves nothing that a later destroy, `status`, `drift` or `diff`
  would take for a running deployment. With `--delete-data` it loses its record too. Without
  it, the record stays, marked `dataKeptBy` (that destroy's run id): it describes the data the
  destroy kept (Compose volumes, PersistentVolumeClaims and a namespace Bastion created, VM
  data directories), so a later `destroy --delete-data` still finds the claims of a release the
  stack has dropped since. That destroy adds to the record what the preserved deployed render
  installs (including releases from `values/*.yaml` and Bastion-managed Secrets from `README.md` /
  `values/*.yaml`, so legacy state directories written before per-attempt records still remove and
  retain releases added by an earlier failed upgrade) and, when the record names no cluster, the
  cluster it can read (also when a repeated data-keeping destroy reconstructed the render); a
  target without a record (a state directory written before attempts were recorded) gets one from
  its deployed render.
  `status` reports the target as not deployed, with `dataKeptBy`. The next successful
  deployment replaces the record (a `provision` keeps `dataKeptBy`: it deploys no application).
  `deploy`, `apply` and `provision` make the same comparison before they change anything and
  refuse a target whose record names other values (BST-5207, exit 5): a second deployment under
  the new names would leave the first one running and untracked. Destroy the target with the
  stack as deployed first, or remove its record when that deployment no longer exists. A record
  whose only run is its `pendingRun` (no deployment of the target succeeded) refuses the same
  way: the attempt may have installed something under those names before it failed. This is
  fail-closed: an attempt that failed at a read-only preflight, or whose infrastructure plan was
  not confirmed, created nothing but leaves such a record too, and a deployment under other
  names stays refused until a destroy with the stack as that run had it removes the record, or
  you remove the record (and the target's deployed render directory, which is compared instead
  when there is no record). Data a destroy kept is protected the same way: remove it with
  `destroy --delete-data` and the stack as deployed, or remove the record to leave it in place
  untracked.

  A Kubernetes target's record also names the cluster, not only the kube context: the uid of
  its `kube-system` namespace (`clusterUid`), which `deploy` and `apply` read before they change
  anything (`kubectl --context <ctx> [--kubeconfig <file>] get namespace kube-system`; this
  needs `get` on that namespace). The same context name in another kubeconfig can reach another
  cluster. When the cluster the context reaches now is not the recorded one, or cannot be
  identified, `deploy` and `apply` refuse (BST-5207), and `destroy` removes nothing for the
  target and reports it `failed` (BST-5206), since in another cluster it would find nothing and
  report success. Select the kubeconfig the target was deployed with, or remove the record if
  that cluster no longer exists. The record is written before the first step, so a first
  deployment that fails is bound to its cluster as well. When a deployment cannot read the uid
  (RBAC), it notes that and records the context name only, as records of older builds do; the
  next deployment that can read it records it.

  Two Kubernetes targets of one environment must not reach the same namespace of the same
  cluster: they would install the same releases and Secrets, and a destroy of either would
  remove the other's. Validation refuses the same context and namespace (BST-3066), but two
  context names can reach one cluster. `deploy`, `apply` and `destroy` therefore refuse, before
  they change or remove anything (BST-5210, exit 5), when two selected targets resolve to the same
  cluster uid and namespace, or when a selected target (including an unrecorded target in
  `destroy --target`) uses a namespace that an unselected sibling target of the environment also
  has deployment evidence for. On `destroy`:
  - Two **selected** targets in the same namespace are refused when both cluster uids are readable
    and equal; when either uid cannot be read (namespace-scoped RBAC), the run proceeds because
    both targets are being destroyed in that run (e.g., whole-environment `destroy`).
  - A selected target vs an **unselected** same-namespace sibling fails closed with BST-5210
    unless both the selected target's live uid AND the sibling's deployment-time recorded
    `clusterUid` are known and distinct (a live context probe never clears an unbound sibling,
    because its context could have been repointed). To destroy when a sibling has no recorded uid,
    select both targets in one run (`--target a --target b` or omit `--target` to destroy the
    whole environment), or redeploy the sibling with `get` on `kube-system`.
  On `deploy`/`apply`, a selected target that shares a namespace with another selected target or
  with a recorded deployment is refused as well while their clusters cannot be proven distinct: a
  uid that cannot be read (RBAC), or a record without a `clusterUid`. When the selected target's own
  record names a uid that cannot be read now, the refusal is BST-5207.
  Give each target its own namespace, or grant `get` on the `kube-system` namespace.
- A destroy for which nothing was deployed from this state directory (no deployed render of a
  selected target and no `deploy`, `apply` or `provision` in the history: another stack or
  environment name, another `--state-dir`) fails with BST-7002 after the confirmation instead of
  reporting success, and removes nothing. The exception is a selection whose every target has
  managed infrastructure in a remote state backend (`s3`, `azurerm`, `gcs`). That destroy runs
  from any state directory, for example a fresh CI runner (the cloud-qualification teardown
  dispatch), and the destroy plan's owner check (BST-5204, BST-5205) is its safeguard. A
  selection that mixes such targets with others fails with BST-7002 naming the others.
- Kubernetes ownership: Helm releases carry the labels `bastion.ferrumedge.com/stack`,
  `/environment` and `/ownership=managed` (`helm upgrade --labels`). Destroy first takes the
  coordination Lease (a live Lease of another run stops it before anything is removed, BST-5002;
  destroy never takes over a live Lease), renews it before each removal and releases it at the
  end. What it looks for is the layout's releases, Secrets, ConfigMap and rendered `manifests/`
  objects plus those the target's deployment record lists: each deployment records, before its
  first step, what it may install and keeps what earlier runs to the same kube context and
  namespace recorded (failed attempts included), because a deployment never removes a release
  or Secret the stack dropped. A record
  that cannot be read removes nothing for the target (`failed`). It uninstalls only those
  releases that `helm list --selector <those labels>` returns (if `helm list` fails, nothing at all is removed: the target's destroy is `failed`;
  if a release of one of those names exists in any state Helm lists without the labels, nothing
  of the target is removed either, before any uninstall: its pods may use the PVCs, Secrets and
  ConfigMap destroy would delete, so the target's destroy is `failed`, BST-5302;
  if an uninstall fails, the target's PVCs, Secrets, ConfigMap and namespace stay, because the
  release's pods may still use them), deletes PVCs only of owned `ferrum-postgres`/`ferrum-nexus` releases, and deletes Secrets and
  the ConfigMap by name only after reading their labels; an object without them is
  reported `skipped` and left in place. Before those Secrets, it deletes the ExternalSecrets and
  Certificates of the rendered `manifests/` that carry the labels, then the Secret each one's
  controller wrote for it (read before the object goes: owned by that ExternalSecret, or issued
  by cert-manager for that Certificate; a Secret of that name written otherwise, and a foreign
  ExternalSecret or Certificate, are `skipped` and keep the namespace). cert-manager leaves a
  Certificate's Secret behind, and once the Certificate is gone nothing shows that it was issued
  for Bastion's object, so before deleting the Certificate Bastion adds this stack environment's
  ownership labels to that Secret (`kubectl label secret <name> <labels> --resource-version <rv>`,
  at the version it just read, never overwriting another value; this needs `patch` on Secrets).
  A retry after a failed Secret delete then still removes it. If the labels cannot be added, the
  Certificate is not deleted either; nor is an ExternalSecret or Certificate whose Secret cannot
  be read (`failed`), so a later destroy can still read, label and remove both.
- `--delete-data` deletes a namespace Bastion created (by name, labels checked), and only while
  the stack has `kubernetes.createNamespace` (the default; with `false`, destroy never deletes
  the namespace, even one an earlier deployment created, and reports it `skipped`), only when this
  destroy skipped nothing in it (a foreign release, Secret or ConfigMap would go with it) and a
  fresh listing finds no object without this stack environment's ownership labels. The listing
  covers every namespaced resource type the API server can list
  (`kubectl api-resources --verbs=list --namespaced -o name`: RBAC objects, NetworkPolicies and
  custom resources included), except Events and the virtual `*.metrics.k8s.io` types; it reads
  names, uids, labels, owner uids, types and deletion timestamps only. Kubernetes-created
  defaults (`kube-root-ca.crt`, the `default` ServiceAccount and its legacy `default-token-*`
  Secret) and objects already being deleted do not count. A dependent
  (`metadata.ownerReferences`) whose owner is listed too is judged by its owner; a dependent
  whose owner is gone, and an `Endpoints` object without its Service, are left for the garbage
  collector: destroy re-lists every 3 s for up to 30 s, and counts them if they remain.
  Otherwise the namespace is reported `skipped`, naming what remains; a discovery or listing that
  fails or cannot be parsed keeps it too and is reported `failed` (BST-6013 when unparsable or
  empty). The Lease is renewed before that listing, so `kubectl delete namespace` is the next
  call after the listing that found the namespace clean. That listing is not one snapshot:
  `kubectl get` lists each resource type with its own API request, one after another, and
  Kubernetes cannot keep other writers out of a namespace. So an object that another tool or
  person creates in the namespace from the start of the final listing to the delete (in a type
  already listed: the whole listing, dozens of requests on a cluster with many custom resource
  types, not one round trip) is deleted with it, and once the delete is issued nothing can undo
  it. This affects only `destroy --delete-data`, and only a namespace Bastion created
  (labels checked) while the stack has `createNamespace`: stop every other writer to that
  namespace for the whole destroy, or set `kubernetes.createNamespace: false` so Bastion never
  deletes the namespace.
- Infrastructure destroy of a target whose provision succeeded according to the history, and
  that no later destroy undid, reports `failed` instead of "destroying" nothing:
  - with local state (no remote `infrastructure.backend`) whose state file is missing (BST-6301:
    resources may still exist), before any plan;
  - with any backend, when the destroy plan deletes nothing (BST-6302: the selected state may
    not be the one it was provisioned with, or was emptied outside Bastion), before applying it;
  - after `tofu apply` of the destroy plan, when `tofu state list` still reports managed resources
    or fails (BST-6303: partial destroy or transient state-read error — local state and the
    deployment record are kept; a succeeded `tofu apply` is journaled as `<target>/infra-destroy-apply`
    so a retry after a transient state-read error verifies the empty state directly instead of
    tripping BST-6302).
  No `TF_CLI_ARGS`, `TF_CLI_ARGS_*`, `TF_WORKSPACE` or `TF_DATA_DIR` variable of the caller's
  environment reaches `tofu`/`terraform` (only `TF_VAR_*` and non-targeting settings pass through),
  preventing a stray `-target` filter from narrowing a full destroy.

  Without such a provision (a fresh state directory), an empty destroy plan is nothing to
  destroy. A target whose application teardown failed (a failed `helm uninstall`, Ansible
  removal or `docker compose down`, or a removal not attempted because ownership could not be
  read) keeps its infrastructure: its workloads may still run on it, so the infrastructure
  destroy is reported `skipped`, and runs with the next destroy once the teardown succeeds. So
  does a target whose teardown left an application object in place although it is still there
  (a Secret, ConfigMap, ExternalSecret or Certificate of Bastion's names without this stack
  environment's ownership labels, or one whose ownership or Secret origin could not be read; a
  Helm release without the labels already failed the target, BST-5302): what uses it may still
  run on that infrastructure (on the blueprint's database, for example), so the infrastructure
  destroy is `failed` (BST-5309,
  naming what was left) and nothing of it is planned or applied. (Compose and Ansible removals
  leave nothing in place without failing: `down` is refused for a project holding foreign
  objects, BST-5307, and the remove playbook fails on a host that is not this stack
  environment's.) Data kept on purpose is not in question, since infrastructure destroy needs
  `--delete-data`. A
  destroy undoes a provision when it succeeded for the target, or when the target's
  infrastructure destroy succeeded within a partial or failed destroy: each destroy records
  `<target>/infra-destroy` in the history.
- Destroy works from the deployed render (`deployed/<stack>/<env>/<target>`). A selected target
  without one (never deployed from this state directory, or its directory was removed) is
  rendered from the current stack first. So is a target whose render a later, failed deployment
  wrote for other names than its record (the stack names the recorded ones by then). Any other
  existing target directory is never re-rendered. Protected environments
  need a remote backend for managed infrastructure (BST-3094).
- In protected environments a saved infrastructure plan that destroys or replaces resources, or
  whose summary cannot be read, is applied only with `--allow-destroy` or after typing the
  environment name again at the plan summary (BST-5105).
- Protected environments refuse experimental components (ADR-0009) unless
  `--allow-experimental` is given (BST-5106): the stack's profile; on `deploy`/`apply`, the
  selected target types; on `provision`/`apply`, the infrastructure providers (and so the
  blueprints) of managed infrastructure. The validation warnings (BST-2011, BST-2014) remain.
- Protected environments need `--confirm <env>` to deploy, or the environment name typed at the
  prompt (a `--non-interactive` run needs the flag, BST-5101). They never accept
  `--update-lock`, refuse Foundry static auth and in-cluster evaluation databases, and honour
  maintenance windows and promotion (`promotesFrom`, BST-5103).
- One deployment or destroy per stack/environment at a time (local lock, plus the Kubernetes
  Lease).

## Diagnostics

Codes are stable: `BST-1xxx` loading and usage, `BST-2xxx` catalog and compatibility,
`BST-3xxx` semantic validation, `BST-4xxx` rendering, `BST-5xxx` policy and locks,
`BST-6xxx` tools and secrets, `BST-7xxx` verification, `BST-8xxx` init, `BST-9xxx` internal.
Every code of the CLI:

| Code | Rule |
|---|---|
| BST-1000 | a command failed on diagnostics of which none is an error (a fallback, not expected) |
| BST-1001 / 1002 | the stack file does not match the JSON Schema (fields: [stack file reference](../docs/stack-file.md)) / one environment does not match it once the profile defaults and its `overrides` are merged |
| BST-1003 / 1004 | a file, such as the stack file, is not valid YAML / the stack file cannot be read (`--stack`) |
| BST-1010 | the environment is not defined in the stack file |
| BST-1011 | an environment `inherits` from an unknown one, or from itself through others |
| BST-1012 | an environment, a target of one environment, or a host name in `vm.hosts` of one target is defined more than once |
| BST-1020 / 1021 | the command needs `--env` / `--target` names a target the environment does not have |
| BST-1100 | internal: a state record cannot be serialized |
| BST-2001 | the suite release is not in the catalog of this build, or for `init` the catalog has no stable, supported one |
| BST-2002 | the suite pins a product version that the catalog does not have, or for `build nexus` no Nexus version |
| BST-2003 | the suite's support status is not `supported` (warning) |
| BST-2004 / 2005 | `lock`: the new suite is not newer than the locked suite or does not list it in `upgradeFrom` / the stack names an older suite than the lock (downgrade, refused even if that suite lists the locked one in `upgradeFrom`); exit 3, lock unchanged (ADR-0012) |
| BST-2006 | `lock`, `render`, `plan`, `deploy`: `products.nexus.image.reference` was built from another Nexus commit than the suite pins, according to the lock on disk, a recorded `build nexus` or a deployed render; or, for a local build on Compose, the image tag no longer names the recorded image; exit 3, lock unchanged (ADR-0012) |
| BST-2010 / 2011 | profile status (ADR-0009): `planned`/`unsupported` is an error (exit 3), `experimental` a warning |
| BST-2012 | the profile does not support the target type |
| BST-2013 / 2014 | the target type is not qualified for deployment (`planned` or `unsupported`) / the target type or the infrastructure provider is `experimental` (warning) |
| BST-2015 / 2016 | the infrastructure provider is not in the catalog, or `planned` or `unsupported` / the blueprint is not one of that provider's in the catalog |
| BST-2020 / 2021 | Edge / Nexus does not support the database engine |
| BST-2022 | an enabled product is not part of the profile (warning) |
| BST-3001 / 3002 | Edge file mode needs `products.edge.configFile` / that file does not exist |
| BST-3003 / 3004 | Edge `database` and `cp-dp` mode need `products.edge.database` / the database that Edge or Nexus names is not in `spec.databases` |
| BST-3005 | SQLite cannot back a cp-dp control plane, and allows one Edge replica |
| BST-3006 / 3007 | Nexus needs Edge enabled / needs `products.nexus.database` |
| BST-3008 | a managed database is PostgreSQL or SQLite |
| BST-3009 / 3012 | Edge `backendAllowIps` and Nexus `allowPrivateUpstreams` must agree (Nexus publishes only with public-only Edge egress or the private opt-in) |
| BST-3010 / 3011 | Foundry needs Edge enabled / Foundry `authMode: static` is refused in protected environments |
| BST-3013 | `products.edge.http3` needs frontend TLS (Edge starts no HTTPS/QUIC listener without it) |
| BST-3014 / 3015 | Edge and Nexus cannot share one SQLite database / Edge with SQLite is not rendered for Kubernetes targets |
| BST-3016 / 3017 | frontend TLS sources per target type (compose: generated or certFile+keyFile; kubernetes: generated or kubernetesSecret; VM: not rendered, warning) |
| BST-3018 | a stack value that reaches the Ansible inventory or group_vars contains `{{`, `{%` or `{#` (Ansible would evaluate it on the controller) |
| BST-3019 / 3021 | blueprint-installed Edge: `resources_yaml` comes from `products.edge.configFile` only; the blueprint's Edge mode variable must match `products.edge.mode` |
| BST-3020 | GitForgeOps `ownershipMode: exclusive` together with Nexus: it would remove what Nexus creates in the shared Edge namespace |
| BST-3022 | `spec.backup.enabled: true`: Bastion does not schedule, run or restore backups (ADR-0011) |
| BST-3023 / 3024 | `infrastructure.backend.config` holds a credential parameter (never written to `backend.tf`; authenticate the backend natively) / a key that is not a documented non-secret parameter of the backend type |
| BST-3025 | two targets of the stack select the same remote state (bucket and key, storage account, container and key, or bucket and prefix), as OpenTofu resolves it in the default workspace Bastion uses: an s3 `workspace_key_prefix` does not make two states distinct |
| BST-3026 | an environment's `overrides` set `products.nexus.image`: the lockfile pins one Nexus image for the whole stack, so set it in the stack spec only |
| BST-3030 / 3031 / 3032 / 3033 | protected environments: Foundry or Nexus on Kubernetes needs Edge admin TLS / no `generate` secrets with Compose or VM targets / no managed (evaluation) database on Kubernetes / cp-dp gRPC needs TLS |
| BST-3040 | a secret that the configuration requires, or the `url` of a referenced database that an enabled product uses (not SQLite), is not declared |
| BST-3041 | `kubernetes` and `externalSecret` references work only in environments whose targets are all Kubernetes; `edgeDpAdminJwt` may use them wherever no VM data plane needs it |
| BST-3042 / 3043 | one Kubernetes Secret takes some keys from an existing Secret and others from another source / its `kubernetes` references name different Secrets or another key than the chart reads, or `externalSecret` references are mixed with values Bastion would write |
| BST-3044 | an enabled product uses the managed PostgreSQL, which needs a `postgresPassword` that Bastion can read, to build the database URLs |
| BST-3045 | the viewer JWT secret differs from the admin and CP/DP secrets; the data-plane admin JWT secret (`edgeDpAdminJwt`) differs from the admin, CP/DP and viewer secrets (by reference in `validate`, by value in `deploy`) and is not read from `ferrum-edge-credentials` |
| BST-3046 | `edgeCpDpJwt` must differ from `edgeAdminJwt` |
| BST-3047 | the `url` of a referenced database that an enabled product uses (not SQLite) cannot be `generate` |
| BST-3048 | the existing Secret that supplies `foundryOidcClientSecret` must also hold the key `client-id` (warning) |
| BST-3049 | `nexusBootstrapToken` is recommended with Nexus (warning) |
| BST-3050 | `products.edge.env` holds a name that Bastion sets from a stack field, or one that carries secret material |
| BST-3060 / 3061 / 3062 | a Kubernetes target needs an explicit `context` and `namespace` / a target has the settings block of another type / a VM target needs exactly one of `vm.hosts` and `vm.inventoryFile`, unless its blueprint installs Edge (then neither, BST-3073) |
| BST-3063 | two compose targets would share a Compose project (`compose.projectName`, default `<stack>_<env>`, the name `deploy` passes) |
| BST-3064 | cp-dp mode is not offered on compose |
| BST-3065 | cp-dp VM hosts: a host of a role `all` target in neither `ferrum_cp` nor `ferrum_dp`, or a host in both after the target role adds its group (`site.yml` would run only the control-plane play there, with the mode of whichever group's vars Ansible merges last) |
| BST-3066 | two Kubernetes targets of an environment have the same context and namespace |
| BST-3067 | the database engine is not available on Compose targets: Edge database mode runs on PostgreSQL there, Nexus on SQLite or PostgreSQL |
| BST-3068 | Foundry `authMode: trusted-proxy` on Compose needs the production overlay, which the CLI does not render |
| BST-3069 | a VM target cannot use a managed database |
| BST-3070 / 3071 | cp-dp mode needs a control plane and a data plane among the targets / the target `role` needs cp-dp mode |
| BST-3072 / 3074 | a data-plane target needs a reachable control plane (a data-plane-only target, VM or Kubernetes, connects to VM control planes; on Kubernetes alone use one target with role `all`; a Kubernetes data plane, or a VM data plane with inline hosts, needs control-plane hosts inline in `vm.hosts`, since Bastion does not read a `vm.inventoryFile`; a VM target with inline hosts runs what its hosts' groups say, as `site.yml` plays them (a control plane on hosts in `ferrum_cp`, a data plane on hosts in `ferrum_dp` and not in `ferrum_cp`), so a role `all` target whose hosts are all in `ferrum_dp` is a data plane here and in BST-3070, and the generated CP gRPC URLs are those of the hosts in `ferrum_cp`) / Kubernetes DPs of VM CPs need gRPC TLS material the CLI can share (suppressed while BST-3088 refuses VM CP gRPC TLS) |
| BST-3073 | blueprint-installed VM fleet: no Ansible, no secret delivery to instances |
| BST-3075 | Foundry or Nexus is enabled in an environment with no eligible target (blueprint-installed VM fleets install Edge only; data-plane targets do not run Foundry or Nexus) |
| BST-3076 | Nexus allows strictly one active writer: `ferrum_nexus` on a data-plane VM target, multiple hosts in `ferrum_nexus`, or multiple active Nexus targets (including mixed target types, external VM inventories, or live/pending deployed sibling targets) sharing a referenced non-SQLite (`ownership: referenced`, `engine != sqlite`) Nexus database (`destroy` remains allowed for teardown of duplicate writers) |
| BST-3077 / 3078 | cp-dp gRPC TLS on Kubernetes: data-plane pods mount a CA-only Secret (`grpcTls.caKubernetesSecret` for `cert-manager`, and for `existing` with a Kubernetes control plane, which also needs `kubernetesSecret`) / `caKubernetesSecret` is grpcTls-only, not for `generated`, and never the server Secret |
| BST-3079 | an inline VM host in `ferrum_foundry` or `ferrum_nexus` (whether or not the product is enabled: `site.yml` runs the role on every host in the group) is not also in `ferrum_edge` (`ferrum_cp` in cp-dp mode): Foundry and Nexus reach the Edge admin API on their own host's loopback (`http://127.0.0.1:9000`), and Bastion does not expose the VM Edge admin API beyond loopback |
| BST-3080 / 3082 / 3083 | `rollout.waves` names an unknown target / names a target twice / puts a data-plane target before a control-plane target |
| BST-3081 | `promotesFrom` names no other environment of the stack |
| BST-3084 / 3085 | two compose targets of the stack would get overlapping private networks (`compose.networkSubnet`, default `10.231.<n>.0/24` with `n` derived from the Compose project name): an error within one environment (one Docker daemon), a warning across environments (Docker refuses overlapping pools on one host). A `deploy` that Docker refuses with `Pool overlaps` names the subnet and `compose.networkSubnet` |
| BST-3086 / 3087 | Foundry OIDC on Kubernetes: `redirectUrl` is `https://<host>/oauth2/callback` and `emailDomains` is not empty / a generated `foundryOidcCookieSecret` length oauth2-proxy accepts (omit `length`: 32 characters) |
| BST-3088 | cp-dp gRPC TLS (`grpcTls.mode` other than `disabled`) with a VM target that runs a control plane: Bastion installs no gRPC server certificate on VM hosts, so Edge would refuse to start the control plane; use a Kubernetes control plane, or `disabled` in a non-protected environment (Bastion then sets `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT` on the VM hosts) |
| BST-3089 | `caFile` of `frontendTls`, `admin.tls` or `grpcTls` is accepted but not used on any target type (warning). In mode `existing`, on Compose put the whole chain in `frontendTls.certFile`; on Kubernetes the CA is part of the Secrets you name |
| BST-3090 | infrastructure with `ownership: managed` needs a `blueprint` |
| BST-3091 | no Nexus image is set for a Kubernetes target (warning): set `products.nexus.image.reference` or run `build nexus --push` |
| BST-3092 | `foundry.oidc` needs `authMode: trusted-proxy` |
| BST-3093 | `infrastructure.variables` sets a common blueprint variable, which Bastion sets itself |
| BST-3094 | managed infrastructure in a protected environment needs a remote state backend (s3, azurerm, gcs) |
| BST-3095 | Edge file mode has a read-only admin API, so Foundry can only show the configuration (warning) |
| BST-3096 / 3097 | `products.edge.env` / `products.edge.admin.tls` is not applied on Compose targets (warning) |
| BST-3098 | `products.edge.admin.tls` needs `kubernetesSecret` with `mode: existing` on Kubernetes targets, and `issuerRef` with `mode: cert-manager` |
| BST-3099 | Foundry static auth runs one replica (sessions live in process memory); set `products.foundry.replicas: 1` |
| BST-3110 | `products.edge.admin.allowedCidrs` is refused on Compose targets, whose bundle fixes the admin allowlist |
| BST-4001 / 4002 | the lockfile is missing or stale: run `lock` / is not valid JSON |
| BST-4003 | `--update-lock` is refused for protected environments |
| BST-4010 | the lock has no image of a product, of the Edge variant or of a dependency |
| BST-4011 | Nexus has no image to deploy, or for a Kubernetes target none that is pinned by digest |
| BST-4101 | render refuses a directory Bastion did not write |
| BST-4102 | render refuses a path outside the render directory |
| BST-4103 | this build does not contain the Compose bundle, the Ansible bundle or a chart, so only the parameter files are rendered (warning) |
| BST-4104 | frontend TLS cert-manager is not rendered on Kubernetes targets (refused by `validate` and `render`) |
| BST-4105 | generated values do not match the chart's `values.schema.json` |
| BST-4106 | `observability.prometheus.serviceMonitor` is not rendered for a release whose admin API cannot be scraped: the data-plane release (data planes keep the admin API on loopback and hold no admin TLS key), or a release without admin TLS when the chart would need it |
| BST-4107 | Edge NetworkPolicy admits the admin port only from Foundry/Nexus pods; data planes reach the control plane on the CP/DP gRPC port (50051) only, through Bastion's `ferrum-cp-grpc-from-dp` NetworkPolicy |
| BST-4108 / 4109 | VM: the `region` of an `aws` reference is not passed to the host, whose own AWS configuration counts / `products.edge.admin.tls` is not delivered to the hosts (warnings) |
| BST-4110 | the files of a finished run in `deployed/` are no longer as they were rendered, so they do not become the baseline of `verify`, `drift` and `diff`; the deployment itself and the other targets of the run are recorded. Deploy again. With exit 6: this build does not contain the blueprint that `infrastructure.blueprint` names |
| BST-4111 | the lock names no gateway chart under `kubernetes/helm/vendor/` for the Edge version |
| BST-4112 | render refuses a cp-dp gRPC TLS Secret it cannot name (server or data-plane CA) instead of falling back to plaintext or the server Secret |
| BST-4113 | render refuses a data-plane target with no control-plane URL (validate reports the topology, BST-3072) |
| BST-5001 | another process on this machine holds the deployment lock of the environment |
| BST-5002 / 5003 | Kubernetes Lease held by another run, lost race, or lost during the run ("Lease lost": taken by another run, gone, or a renewal Conflict) / Lease unreadable |
| BST-5010 / 5011 | no run has this ID, or it is not a valid one / the run's record cannot be read |
| BST-5012 | `--resume`: the run cannot be continued, because the stack environment, lock, command, target selection or rendered input differs, it already succeeded, or a later run followed it: start a new run |
| BST-5013 | a deployment record (`.bastion/deployments/<stack>/<env>/<target>.json`) cannot be read, or is of another stack, environment or target (copied or restored into the wrong place); deploy, destroy and status stop (exit 1) |
| BST-5014 | `--retire-vm-host`: invalid hostname, used with `provision` or without a selected Ansible-managed VM target, or names a host still declared in inline `vm.hosts` or external `vm.inventoryFile` |
| BST-5015 | the run was stopped because its record could not be saved in the state directory |
| BST-5101 / 5104 | a run on a protected environment / the infrastructure apply was not confirmed: pass `--confirm <env>` or type the environment name at the prompt (a `--non-interactive` run needs the flag); `--yes` also confirms the infrastructure apply of an environment that is not protected |
| BST-5102 | outside the environment's maintenance window; `--ignore-maintenance-window` |
| BST-5103 | the `promotesFrom` environment has not been deployed and verified with this lock on every target |
| BST-5105 | protected environment: the saved infrastructure plan destroys or replaces resources (or is unreadable); `--allow-destroy` |
| BST-5106 | protected environment uses experimental components; `--allow-experimental` |
| BST-5201 / 5202 | destroy of a protected environment needs `--allow-protected` / destroy was not confirmed (`--confirm <env>`, or the environment name typed at the prompt) |
| BST-5203 | destroy of a target with managed infrastructure without `--delete-data`: the whole blueprint (database, disks, load balancer) would go; refused before any prompt or removal (policy, exit 5) |
| BST-5204 / 5205 | infrastructure destroy, provision and apply: the selected state (its ownership output, or the tags of a resource it holds or the plan deletes or changes) names another stack, environment or target / its owner cannot be established (and, for provision and apply, the plan would change its resources); nothing is destroyed or applied for that target (`failed`) |
| BST-5206 | destroy: the stack no longer names what a target may run (`identity` in its deployment record, written before each deployment's first step, or without one in its deployed `bastion.render.json`: Compose project, kube context or namespace, VM inventory file, infrastructure blueprint), the deployed render records no identity, or the environment has a record or deployed render of a target the stack no longer has; refused before any prompt or removal (policy, exit 5). Also a Kubernetes target whose kube context now reaches another cluster than its record names (`clusterUid`), or one that cannot be identified: nothing is removed for it and it is `failed` |
| BST-5207 | deploy, apply, provision: a target's record (its last successful deployment, an attempt that did not succeed, marked `pendingRun`, or the data a destroy without `--delete-data` kept; without a record, the render of its last attempt) is under other names (Compose project, kube context or namespace, VM inventory file; infrastructure provider or blueprint) than the stack gives, or its kube context now reaches another cluster than the record names (or one that cannot be identified); refused before anything changes (policy, exit 5). Fail-closed: an attempt that created nothing (failed at its preflight) is refused the same way until its record is destroyed or removed |
| BST-5210 | deploy, apply, destroy: two Kubernetes targets of the environment reach the same namespace of the same cluster (the same `kube-system` uid through different kube contexts), or in `destroy --target` an unselected same-namespace sibling has no deployment-time `clusterUid` binding or the selected target's uid cannot be read; refused before anything changes or is removed (policy, exit 5). When two same-namespace targets are both selected in `destroy` (e.g. whole-environment destroy) and either uid cannot be read, `destroy` proceeds; `deploy`/`apply` refuse a selected target that shares a namespace with another selected target or a recorded deployment whenever distinct cluster uids cannot be proven (BST-5207 when its own recorded uid cannot be read now). Also: a namespace already bound to another target (`ConfigMap/ferrum-bastion-target`) or holding Bastion resources this state directory has no record of, and two Compose targets of the environment with the same project name, or a project name already recorded for another target |
| BST-5301 / 5302 / 5303 / 5304 / 5305 | a namespace, Helm release, Secret, the Edge resources ConfigMap (`ferrum-edge-resources`), or an ExternalSecret or Certificate of `manifests/` of the same name exists without this stack environment's ownership labels (never taken over); found by the deploy preflight before anything is changed, and again by each step. In `destroy`, a Helm release of the target's names without the labels (BST-5302) fails the target before anything of it is removed |
| BST-5306 | a Secret that a rendered ExternalSecret or Certificate would write exists without the ownership labels and was not written by that controller for Bastion's object (the controller would overwrite it) |
| BST-5307 | the Compose project (`<stack>_<env>` or `compose.projectName`) holds a container, network or volume without this stack environment's ownership labels (a network or volume with a name the project's Compose files resolve to counts whatever Compose project label it carries); `up` and `down` act on the whole project, so neither is run |
| BST-5308 | the Kubernetes Lease `bastion.<stack>.<env>` exists without this stack environment's ownership labels; it is never taken over, expired or not and with `--force-unlock`, renewed or deleted |
| BST-5309 | destroy: the application teardown of a target with managed infrastructure left an object in place although it is still there (not created by Bastion for this stack environment, or its ownership or Secret origin unreadable); it may still run on, or use, that infrastructure, so the infrastructure is not destroyed (the target's destroy is `failed`) |
| BST-6000 / 6001 | a tool the command needs is not installed / Docker Compose v2 is not installed |
| BST-6002 / 6003 / 6004 | an external command could not be started / timed out (`--timeout`) / failed |
| BST-6005 | the operator interrupted the run (Ctrl-C, SIGTERM or SIGHUP); no later step was started |
| BST-6010 | a Kubernetes step cannot run: the target has no layout, the release is unknown, or data for the cluster cannot be built or listed |
| BST-6011 / 6012 / 6013 | ownership labels unreadable or object created/removed concurrently / `helm list` printed no JSON / live objects unreadable (drift workloads; the objects of a namespace before `destroy --delete-data` deletes it; the containers, networks and volumes of a Compose project before `up` or `down`) |
| BST-6014 | a rendered manifest of `manifests/` cannot be read as Kubernetes objects of the target's namespace (edited by hand?): render again |
| BST-6015 | VM `deploy` (`site.yml`) or `destroy` (`remove.yml`): `ansible-inventory --list` failed, returned unsafe hostname characters or no Ferrum hosts (except `destroy` when all recorded hosts are explicitly retired), or Ansible exited 0 without emitting `BASTION_PLAYBOOK_COMPLETE` (matching recorded `vmHostIds`) and a clean `PLAY RECAP` for every recorded VM host (`DeploymentRecord.vmHosts`, minus any `--retire-vm-host`), blocking managed-infrastructure teardown on `destroy` |
| BST-6016 | compose `deploy`: the project's existing `bastion` network has another subnet than the one rendered for it (a deployment from before the per-project default `10.231.<n>.0/24`, or a changed `compose.networkSubnet`). Compose may reuse the network while Edge allows its admin API from the rendered range, so `deploy` stops before `up`: set `compose.networkSubnet` to the existing subnet, or `destroy` (volumes are kept without `--delete-data`) and deploy again |
| BST-6100 / 6101 / 6102 | the CLI of a secret store is not installed / could not be started / could not read the secret |
| BST-6103 / 6104 | the variable of an `env` reference is not set / the file of a `file` reference cannot be read |
| BST-6105 | Bastion needs the value of a secret whose reference (`kubernetes`, `externalSecret`) leaves it in the cluster |
| BST-6106 | an `aws` reference with `jsonKey`: the secret is not JSON, has no such key, or the value of the key is not a string |
| BST-6107 / 6108 / 6109 | a secret value is empty / contains a newline / contains a quote or newline that a Compose env file cannot hold |
| BST-6110 | an existing Kubernetes Secret that the stack refers to is not in the target's namespace |
| BST-6112 | the `nexusSecretKey` is shorter than the 32 characters Nexus requires, or the resolved `foundryOidcCookieSecret` is not 16, 24 or 32 bytes (raw or base64url-decoded), so oauth2-proxy would not start; only its length is reported |
| BST-6113 | Kubernetes `deploy`: an existing owned Secret holding Bastion-generated credentials could not be read, is missing a previously deployed generated key that cannot be recovered from another owned Secret or local state (tracked via `DeploymentRecord.kubernetes.secretKeys` and `bastion.ferrumedge.com/managed-keys`), or disagrees with another owned Secret on the same generated secret (refused before updating any Secret so a fresh runner never splits or silently rotates live credentials; genuinely newly added generated keys are reconciled into existing owned Secrets while preserving existing keys) |
| BST-6120 | this build does not contain the Ansible bundle |
| BST-6130 / 6131 / 6132 / 6133 / 6134 | `build nexus`: this build has no build script / `bash` is not installed / the script could not be started / failed / printed no result |
| BST-6201 | a TLS certificate could not be generated, or a generated one could not be read |
| BST-6300 | an infrastructure step for a target without managed infrastructure |
| BST-6301 | infrastructure destroy found no state although a provision succeeded |
| BST-6302 | infrastructure destroy: the destroy plan deletes nothing although a provision of the target succeeded that no destroy undid (another state selected, or one emptied outside Bastion); nothing is applied (`failed`) |
| BST-6303 | infrastructure destroy: `tofu state list` still reports managed resources or failed after `tofu apply` of the destroy plan; local state and the deployment record are kept (`failed`; `<target>/infra-destroy-apply` is durably journaled with the target's provider, blueprint, backend coordinates and workspace immediately after `tofu apply` succeeds, so retrying against the same backend after a transient read error or interruption verifies empty state directly) |
| BST-7001 / 7002 | a verification check failed / nothing has been deployed from this state directory (`--state-dir`) |
| BST-8001 / 8002 / 8003 | `init`: the stack file already exists / the profile is unknown / `--target` is given more than once, or is not one of `compose`, `kubernetes` and `vm` |
| BST-9001 | a file or directory could not be read or written |
| BST-9002 / 9003 | internal: YAML could not be written / the random number generator of the operating system failed |
| BST-9010 / 9011 | internal: a catalog file is missing from this build / is invalid |
| BST-9020 / 9021 / 9022 | internal: a JSON Schema does not compile / the stack schema is missing from this build / is not valid JSON |
| BST-9030 / 9031 | internal: an environment got lost while the stack was merged |

## Kubernetes conventions

- Foundry and Nexus NetworkPolicies admit pods labelled
  `bastion.ferrumedge.com/<release>-client: "true"` (for example your ingress controller).
- Generated admin TLS: Secret `ferrum-edge-admin-tls`; admin URL
  `https://ferrum-edge-ferrum-gateway-admin.<ns>.svc:9443`. cp-dp gRPC: `ferrum-cp-grpc-tls`
  (server, SAN `ferrum-cp-ferrum-gateway-grpc.<ns>.svc`) and the CA-only `ferrum-cp-grpc-ca`
  mounted by data planes, so the control-plane key never reaches them.
- Ownership labels (render contract section 7) on everything Bastion creates, Helm releases
  included (`helm upgrade --labels`, Helm 3.13 or later; the catalog minimum is newer).
- HTTP/3: `ports.proxyHttps` = `service.httpsPort` = 443 with the
  `net.ipv4.ip_unprivileged_port_start` sysctl, because Edge advertises
  `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (values profile `gateway-http3`).

## Development

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked                      # unit, golden, executor (fake runner) and CLI tests
cargo deny check
BASTION_UPDATE_GOLDEN=1 cargo test --test golden   # regenerate cli/tests/golden after an intended change
```

Tests never call Docker, Helm, kubectl, Ansible or tofu: `runner::FakeRunner` records every
command (argv, environment keys, stdin) and returns scripted output. Fixtures live in
`cli/tests/fixtures/` and are byte-identical to `examples/`.
