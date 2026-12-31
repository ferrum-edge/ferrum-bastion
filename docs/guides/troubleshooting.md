# Troubleshooting

This page is organized by what you see. Each entry names the diagnostic code (`BST-xxxx`), the
exit code, and the fix. The codes and messages are taken from `cli/src`; the full list of rules
is in the [CLI reference](../../cli/README.md#diagnostics).

## Reading an error

Validation problems are listed together, with the environment, the target and the stack path:

```text
error[BST-3099] env=staging: Foundry static auth keeps sessions in process memory and runs one replica; replicas is 2 (at /spec/products/foundry/replicas)
  hint: set products.foundry.replicas: 1 (profiles such as api-management default to 2), or use authMode: trusted-proxy
```

Other errors stop the command at the first problem and print one `error[BST-xxxx]: ...` line,
usually followed by a `hint:`. Warnings (`warning[BST-xxxx]`) never change the exit code.

| Exit code | Meaning | Code ranges you will see |
|---|---|---|
| 0 | success | |
| 1 | runtime or tool failure | BST-5001, BST-5002, BST-5015, BST-6004, BST-6005, BST-7001 |
| 2 | usage or validation error | BST-1xxx, BST-3xxx, BST-6103 |
| 3 | compatibility error: catalog, suite, lockfile missing or stale | BST-2xxx, BST-4001 |
| 4 | partial failure: some targets succeeded, some failed; or not verified: no check of a target passed and at least one was skipped | |
| 5 | safety policy refused or approval required | BST-5101 to BST-5106, BST-5201 to BST-5203, BST-4003 |
| 6 | missing dependency: a tool, a secret-store CLI, a Nexus image, or a bundle not embedded in this build | BST-6000, BST-6001, BST-6100, BST-6120, BST-4011 |
| 130 | interrupted twice: the running tool was killed without waiting (a single interrupt exits 1, BST-6005) | |

The ranges are a guide, not a rule: the exit code printed by the command is what counts.

Three switches help with any failure:

- `-v` prints every external command line (`docker`, `helm`, `kubectl`, `ansible-playbook`,
  `tofu`) to stderr. Secret values are never on a command line, so this is safe to share.
- `-o json` prints one JSON object per command; a command that could not run has `"kind": "Error"`,
  and a wrong command line prints only text to stderr
  ([all cases](../../cli/README.md#json-output)).
- `ferrum-bastion doctor --env <env>` compares your installed tools with the catalog minimums. It
  needs a stack that passes `validate`. To list the tools only, run plain `ferrum-bastion doctor`
  (no `--stack`, `--env` or `--target`) in a directory without a `ferrum-stack.yaml`.

## Validation and the lockfile

### `--env <environment> is required for this command` (BST-1020, exit 2)

`render`, `plan`, `provision`, `deploy`, `apply`, `status`, `verify`, `diff`, `drift` and
`destroy` act on one environment. Pass `--env <name>` (or `-e <name>`). `history` does not need
it: without `--env` it lists the runs of every environment. An environment the stack does not
declare fails with BST-1010 (`environment '<name>' is not defined in ...`).

### A schema error such as `"context" is a required property` (BST-1001, exit 2)

The stack does not match [`schemas/ferrum-stack.v1alpha1.schema.json`](../../schemas/ferrum-stack.v1alpha1.schema.json). The message names the missing or
wrong property and its path, never the rejected value: it may be a secret. A Kubernetes target
without `kubernetes.context` fails this way: Bastion never falls back to your kubeconfig's current
context.

### `ferrum-stack.lock is missing` or `is stale (changed: ...)` (BST-4001, exit 3)

```text
error[BST-4001]: /home/you/ferrum-demo/ferrum-stack.lock is stale (changed: specSha256)
  hint: run `ferrum-bastion lock` (or pass --update-lock outside protected environments)
```

The lockfile records the suite, a digest of that suite's catalog facts, every image digest and binary sha256, and a
digest of the normalized stack. Any change to `ferrum-stack.yaml` that affects the deployment
makes it stale. Run `ferrum-bastion lock`, review the diff of `ferrum-stack.lock`, and commit
both files.

- `ferrum-bastion lock --check` exits 3 when the lock is missing or stale. Use it in CI.
- `--update-lock` on `render`, `plan`, `deploy`, `provision` or `apply` rewrites the lock. A
  protected environment refuses it (BST-4003, exit 5): change the lock with `lock` and review it
  like code.

### `suite release '...' is not in the catalog of this Bastion build` (BST-2001, exit 3)

The catalog is compiled into the binary. A stack that names a newer suite than your build knows
needs a newer build: pull and run `cargo build --release --locked` again. `ferrum-bastion catalog
suites` lists the suites your build has.

### `lock` refuses a suite change (BST-2004 or BST-2005, exit 3)

A stack moves from the suite its lock names to a newer suite only when the newer suite lists it in
`upgradeFrom` (`ferrum-bastion -o json catalog suites`). BST-2004 means there is no in-place path:
go through an intermediate suite that lists yours, if there is one. A path is listed only after it was
rehearsed. BST-2005 means the stack file names an older suite than the lock,
whatever that suite's `upgradeFrom` lists: a rollback after a forward-only migration is a
restore of the pre-upgrade backup, not a re-lock.
The lock is left as it was. If no environment of the stack has ever run the suite in the lock,
delete `ferrum-stack.lock` and lock again. See [upgrading](upgrading.md).

### The Nexus image was built for another commit (BST-2006, exit 3)

The stack's suite pins a Nexus commit, and `products.nexus.image.reference` names an image that the
old lock, a recorded `build nexus` or a deployed render ties to a different one. This happens when
`spec.suite` moves and the reference does not. Run `ferrum-bastion build nexus --push <repository>`, put
the printed reference into the stack file and run `ferrum-bastion lock`. Another tag for the same digest
does not help. `destroy` is not affected.

A Compose deployment of a local build (no reference) fails with the same code when the local tag no
longer names the image that `build nexus` recorded, for example after another version was built with the
same `--tag`, or when that image is gone. Run `ferrum-bastion build nexus` again, then deploy.

### A profile, target type or provider is `planned` or `experimental` (BST-2010 to BST-2015)

`planned` and `unsupported` entries are refused (BST-2010 for profiles, BST-2013 for target types,
BST-2015 for infrastructure providers; exit 3). A profile that does not support the target type
is refused with BST-2012. `experimental` ones produce warnings (BST-2011, BST-2014): their artifacts pass static
checks but the project never applied them. In a protected environment, the current source refuses
experimental components unless you pass `--allow-experimental` (BST-5106, exit 5). Statuses are
listed in [`docs/matrices/providers.md`](../matrices/providers.md) and
[`docs/profiles.md`](../profiles.md).

## Product configuration

### Foundry static auth: BST-3099 and BST-3040 (exit 2)

```text
error[BST-3099] env=staging: Foundry static auth keeps sessions in process memory and runs one replica; replicas is 2 (at /spec/products/foundry/replicas)
  hint: set products.foundry.replicas: 1 (profiles such as api-management default to 2), or use authMode: trusted-proxy
error[BST-3040] env=staging: secret 'foundryBffToken' is required: Foundry static auth requires FERRUM_BFF_AUTH_TOKEN (at /spec/secrets/foundryBffToken)
  hint: declare it in spec.secrets (generate, env, file, kubernetes, externalSecret, aws, azure, gcp, vault or sops)
```

Static authentication keeps Foundry sessions in process memory, so Foundry must run exactly one
replica, and it needs the BFF token secret:

```yaml
spec:
  products:
    foundry:
      enabled: true
      authMode: static
      replicas: 1
  secrets:
    foundryBffToken: {generate: {}}
```

Static auth is for evaluation. A protected environment refuses it (BST-3011, exit 5); use
`authMode: trusted-proxy` behind an identity-aware proxy there. The `local-compose` example
already satisfies both rules.

### Nexus and Edge disagree about private backends (BST-3009, exit 2)

```text
error[BST-3009] env=staging: Nexus refuses to publish unless Edge allows public backends only: products.edge.backendAllowIps is both, and Nexus private upstreams are off on target(s) gateway (at /spec/products/edge/backendAllowIps)
  hint: set products.edge.backendAllowIps: public, or products.nexus.allowPrivateUpstreams: true if Edge must reach private backends
```

Nexus publishes an API only when Edge's egress policy agrees with its own. Either restrict Edge
to public backends (`products.edge.backendAllowIps: public`) or allow private upstreams in Nexus
(`products.nexus.allowPrivateUpstreams: true`). The reverse mismatch (Nexus allows private
upstreams, Edge allows public only) is a warning, BST-3012: Edge will refuse the private backends
Nexus publishes.

Every target type renders both settings, and the rule checks each target's effective value.
Unset `allowPrivateUpstreams` is Nexus's default `false` on Kubernetes and VM targets, but `true` on
Compose: the evaluation bundle allows private upstreams unless the stack says otherwise. So on
Compose the default stack passes, `allowPrivateUpstreams: false` needs `backendAllowIps: public`,
and `backendAllowIps: public` alone draws BST-3012 (set `allowPrivateUpstreams: false` as well).
`bastion.env` carries the explicit values as `FERRUM_EDGE_BACKEND_ALLOW_IPS` and
`FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS`.

### Nexus has no image (BST-4011, exit 6)

Ferrum Nexus publishes no container image. Build one from the catalog-pinned commit:

```bash
ferrum-bastion build nexus                                   # Compose: a local image
ferrum-bastion build nexus --push registry.example.com/ferrum/nexus --platform linux/amd64
```

Kubernetes targets need a digest-pinned registry image: use `--push`, or set
`products.nexus.image.reference` to `repository@sha256:...` yourself (it is recorded in the
lockfile).

### HTTP/3 is refused (BST-3013, exit 2)

`products.edge.http3: true` needs frontend TLS: Edge starts no HTTPS or QUIC listener without a
frontend certificate. Set `products.edge.frontendTls` (for example `{mode: generated}`). The
sources allowed per target type are checked by BST-3016.

### A secret value is missing (BST-6103, exit 2)

```text
error[BST-6103]: ...: environment variable FOUNDRY_OIDC_CLIENT_SECRET is not set
```

A secret declared as `{env: NAME}` is read from the environment of the process that runs
`ferrum-bastion`. Export it, or change the reference. Reading `aws`, `azure`, `gcp`, `vault` or
`sops` references needs that tool's CLI (BST-6100, exit 6).

## Tools and the build

### A tool is not installed (BST-6000, BST-6001, exit 6)

```text
error[BST-6001]: Docker Compose v2 is required (`docker compose` plugin or `docker-compose`) but was not found
```

Install the tool named in the message. Bastion uses `docker compose` when the plugin is present
and falls back to a standalone `docker-compose`. Run `ferrum-bastion doctor` for the full list of
minimum versions.

### A bundle is not part of this build (BST-4103 warning, BST-6120, exit 6)

The native bundles are compiled into the binary from the checkout it was built in. A binary
built from an incomplete tree renders only parameter files (BST-4103) and refuses to deploy VM
targets (BST-6120). Rebuild from a full checkout.

### `render` refuses a directory (BST-4101, exit 2)

`render` writes each target to `<out>/<stack>/<env>/<target>/` (`--out` defaults to `rendered/`
next to the stack file). The check applies to that target directory, not to `--out` itself: it
must be missing or empty, or one Bastion rendered before (it contains `bastion.render.json`). Pick
another `--out`, or empty that target directory yourself.

## Docker Compose on macOS

### Containers cannot see files from the stack directory

The Compose bundle bind-mounts files that Bastion renders below the stack directory (the Edge
resources document in file mode and `config/postgres/nexus-init.sql`, both under
`.bastion/deployed/`). Docker Desktop and colima run containers in a Linux VM and share only some
host paths with it: your home directory by default, not `/tmp` (`/private/tmp`). With a stack
directory outside the shared paths, Docker cannot read those files, and `deploy` fails at the
Compose step (BST-6004, or BST-6003 when a health wait times out).

Keep the stack directory under your home directory, or add its path to the VM's file sharing.
Bastion's own end-to-end scripts keep their work directories inside the repository checkout for
this reason.

### HTTPS works, but HTTP/3 from the host gets no answer

colima's `ssh` port forwarder forwards TCP but not UDP. The host gets no QUIC answer on the
published UDP port, although Edge is listening and the port is published N:N. This is what
`tests/e2e/cli/RESULTS.md` records for scenario 6: HTTPS returned 200 with `Alt-Svc: h3`, a QUIC
probe from inside the Compose network got a version negotiation reply, and the host HTTP/3 request
was skipped.

To test HTTP/3, use a client inside the Compose network, a Linux Docker host, or a VM port
forwarder that carries UDP. This repository does not document a specific colima setting for it.

## Locks and concurrent runs

### `<stack>/<env> is locked by run ...` (BST-5001, exit 1)

Another `ferrum-bastion` process on this machine, with the same state directory, is deploying
the same stack and environment. The lock is an operating-system file lock, released when that
process exits, even if it crashed. Wait for it to finish. When a crashed process left its holder
record behind, the next run prints `recovered the deployment lock left by run ...` and continues.

### `Lease <namespace>/<name> is held by run <run-id>` or `... lost` (BST-5002, exit 1)

Kubernetes targets also take a `coordination.k8s.io` Lease in the target namespace, so two
machines cannot deploy or destroy the same environment at once. `deploy` and `destroy` renew it
before every step and stop if another run has taken it (`Lease ... lost`). Each run deletes its
Lease when it finishes, whether it succeeded, failed or was interrupted once with Ctrl-C, and only
if the Lease has not changed since the run last read it (`kubectl delete --raw` with a
resourceVersion precondition): a Lease another run took over in the meantime stays. A Lease
is left behind when the process was killed (for example with SIGKILL) and after a second Ctrl-C,
which kills the running tool and exits with status 130 at once.

- If another deployment is running, wait for it.
- A Lease counts as held until its `leaseDurationSeconds` have passed since it was last renewed:
  `--timeout` × (number of Helm releases + 2) seconds, and at least 300 seconds. After that,
  the next run takes it over without a flag. A Lease that names a holder but has no readable
  renewal time or no duration counts as held until you take it over.
- If the run that the message names is one you know to be dead, take the Lease over. If it is another run,
  wait for it; `--force-unlock` does not ask who holds the Lease:

  ```bash
  ferrum-bastion deploy --env staging --force-unlock
  ```

- Resuming the run that holds the Lease (`--resume <run-id>`, below) takes it back without
  `--force-unlock`.
- `destroy` takes the Lease too, and removes nothing while another run holds it.

If the Lease exists but cannot be parsed, Bastion does not treat it as free (BST-5003): inspect
it with `kubectl` and delete it by hand only when no deployment is running.

### `Lease <namespace>/<name> exists and was not created by Bastion` (BST-5308, exit 5)

A Lease with the coordination name `bastion.<stack>.<env>` exists in the target namespace without
this stack environment's ownership labels (`bastion.ferrumedge.com/stack`, `.environment`,
`.ownership=managed`), so another controller or tool may use that name. Bastion never takes it
over, renews it or deletes it, even when it has expired and even with `--force-unlock`; the run
changes nothing. Check what uses that Lease (`kubectl get lease <name> -n <namespace> -o yaml`),
then remove or rename it yourself, or deploy this target to another namespace.

## Failed and partial deployments

### A deployment failed halfway: `resume with: ...`

A failed or interrupted `deploy`, `provision` or `apply` prints each step's status and a line
like:

```text
resume with: ferrum-bastion deploy --env staging --resume <run-id>
```

`--resume` re-runs the failed and pending steps of that run and skips the steps that succeeded.
Three kinds of step run again even if they succeeded: the Kubernetes ownership preflight, the
Lease, and the infrastructure `init`/`plan` of a target whose apply has not succeeded yet. A
resumed `provision` or `apply` therefore gates the plan it is about to apply, never the plan
the first attempt saved.
`ferrum-bastion history --env <env>` lists finished runs if you lost the output. A run started with
`--target` prints its targets in that line: a resume must repeat them. Resuming has these
conditions:

- the run must exist in the state directory (`no run ...`, BST-5010);
- it must belong to the same stack and environment (BST-5012, exit 2), the lockfile must not
  have changed since (BST-5012, exit 3, hint `start a new run instead of resuming`), and the
  rendered deployment inputs (`renderDigest`, including `products.edge.configFile`) must match
  what the run recorded (absent or changed refuses with BST-5012, exit 3);
- it must be resumed with the command that started it (`run ... is a deploy run`) and select the
  same targets: repeat its `--target` flags, or give none for a run started without them
  (`run ... selected the targets [...]`; BST-5012, exit 2). A resumed run records its steps
  under its own command and targets, which promotion evidence relies on;
- it must not have succeeded already (`run ... already succeeded`) and no other run of the
  environment may have followed it (`run ... was followed by <command> run ...`, also for a run
  that was cut off after journaling its start, or `run ... was cut off after run ... and left the
  deployment lock`; BST-5012, exit 2; refusing on a recovered lock keeps that lock record in place
  so retries continue to refuse): its succeeded steps may have been undone or changed since,
  and resuming would record them as a new success. Start a new run. The infrastructure planning
  phase keeps the run `running` on disk until apply runs, so a run refused at its infrastructure
  plan gate (BST-5104, BST-5105) or interrupted before apply has not finished and can be resumed.

### `run ... was stopped: its record could not be saved` (BST-5015, exit 1)

Bastion saves each step's start and outcome in `runs/<run-id>.json` of the state directory before
it goes on. When a save fails (it is tried three times within a second), for example because the
disk is full or the directory cannot be written, the run stops: steps that are already running
end, no other step or target starts, and the Kubernetes Lease is released. The command fails
even if every step had succeeded.

The message gives the last saved state and names the steps whose outcome is not saved. Make the
state directory writable, then check on the targets what those steps did. `--resume <run-id>` runs
every step again that is not saved as succeeded. If the run's first record could not be saved, no
step was started and there is nothing to resume (BST-5010): start a new run.

### A run was interrupted (BST-6005, exit 1)

After one Ctrl-C, SIGTERM or SIGHUP no other step or target starts, and the command exits 1, also
when some targets had already succeeded. The run document then has `code` `BST-6005`; resume the
run as above. A run whose last step had already succeeded counts as succeeded.

### Exit 4: some targets succeeded, some failed

With several targets, `deploy` runs them in waves (`rollout.waves`), up to `rollout.maxParallel`
(default 4) or `--max-parallel` at a time. When a target fails, later waves are skipped
(`rollout.haltOnFailure`, default `true`); targets that already succeeded are not rolled back.
Fix the cause and resume the run.

### An external command failed (BST-6004, exit 1)

The message names the command and its exit status, followed by the end of its output with
secret values redacted. Rerun with `-v` to see every command line. For Helm, `helm status
<release>` and `kubectl get events` in the target namespace usually show the cause; for Compose,
`docker compose --project-name <stack>_<env> logs`.

When Compose fails to publish a port (`port is already allocated`), Docker can leave the container
created but attached to no network; `docker compose up` would keep it as it is, unable to reach
PostgreSQL. Free the port and resume: before `up`, `deploy` removes the project's containers that
carry this target's ownership labels and are attached to no network (and only those; volumes and
the other containers are untouched), so Compose creates them again. The step reports them as
`recreated <container>`.

### `another operation (install/upgrade/rollback) is in progress` (BST-6004, exit 1)

Helm marks a release revision `pending-install`, `pending-upgrade` or `pending-rollback` while it works. When Helm is
killed, for example together with `ferrum-bastion`, the mark stays, and Helm refuses every later upgrade
of that release. Check first that no `ferrum-bastion` or `helm` process, here or on another machine, still works on it.
Then remove the record of that one revision; no running workload changes. Steps 2 to 4 of
[A deployment that was cut off](upgrading.md#a-deployment-that-was-cut-off) have the commands, which are limited to
the target's cluster, your stack and environment, and the one release. Do not use `helm rollback` during a suite upgrade.

### A command timed out (BST-6003, exit 1)

Every external command, and every Helm and Compose wait, has a timeout of 600 seconds by default
(the environment's `rollout.healthTimeoutSeconds` when it sets one), and OpenTofu/Terraform commands
at least 1800 seconds. Slow image pulls or a slow cluster can exceed it. Raise it with
`--timeout <seconds>`: an explicit value is used as is, OpenTofu/Terraform included, and wins over
`rollout.healthTimeoutSeconds`, so give `provision` enough for the slowest provider operation. Helm
and Compose receive it as their own wait timeout and get 30 s (Helm) or 60 s (`compose up`) more
before the process is stopped, so they can report the timeout themselves.

### `verification failed` (BST-7001) or `nothing has been deployed` (BST-7002), exit 1

`verify` runs the product health checks (Compose health status, `ferrum-edge health` inside an
Edge pod, Foundry `/api/health/ready`, Nexus `/api/health`, `helm status` of `ferrum-postgres`,
or the Ansible verify playbook). The message lists the checks that failed. A check that cannot
run from your machine is reported as `skipped` with a reason; it neither passes nor fails
verification. When no check passed and at least one was skipped (for example every endpoint of a
fleet behind an internal load balancer), the target is reported as not verified (`skipped`), and
`verify` and `deploy` exit 4. Run `verify` from a machine that can reach the endpoints.

A skipped check named `baseline` means that `verify` does not know what was deployed, or that the
kube context or Docker client now selects another cluster or daemon than the one deployed to; the
detail says which. Select the right one, or deploy again
([Baseline](../../cli/README.md#baseline-of-verify-and-drift)).

BST-7002 means the state directory holds no deployment of this stack and environment. `verify`,
`drift` and `diff` compare with the last successful deployment recorded there, whatever the stack
says since, and `status` and `destroy` need that state too, so run them with the same
`--state-dir` (default `.bastion/` next to the stack file) as the deploy. When a deployment is
recorded but what it deployed cannot be established (files missing, changed, or written by another
version), `verify` exits 4 and `drift` reports `not-checked`, both with the reason; the next
successful `deploy` repairs it. `destroy` fails with it (and removes nothing) when there is neither a deployed
render of a selected target nor a deployment in the history, instead of reporting a success
that left the real deployment running; a renamed stack or environment has its own state.

Managed infrastructure in a remote state backend (`s3`, `azurerm`, `gcs`) is the exception:
destroy reaches it from any state directory, for example a fresh CI runner tearing down what
another runner provisioned. The destroy plan's owner check (BST-5204, BST-5205) then stands
between the operator and another environment's state. When such targets are selected together
with others and nothing was deployed from this state directory, destroy still fails with
BST-7002 and names the others: pass `--target` for the remote-state targets, and destroy the
others from the state directory that deployed them.

## Kubernetes ownership

Bastion acts only on objects it created for the same stack and environment, identified by its
ownership labels. In the current source, an existing object without those labels is refused
(exit 5) instead of being taken over:

| Code | Object | Fix |
|---|---|---|
| BST-5301 | the namespace | set `kubernetes.createNamespace: false` to deploy into a namespace you manage (Bastion then never modifies or deletes it), or choose another namespace |
| BST-5302 | a Helm release with the same name | uninstall or rename that release, or deploy to another namespace. Adopting existing releases is not implemented |
| BST-5303 | a Secret with the same name | remove or rename that Secret, or deploy to another namespace |
| BST-5304 | the file-mode resources ConfigMap `ferrum-edge-resources` | remove or rename that ConfigMap (GitForgeOps or another tool may manage it), or deploy to another namespace |
| BST-5305 | an ExternalSecret or cert-manager Certificate of `manifests/` with the same name | remove or rename that object, or deploy to another namespace |
| BST-5306 | a Secret with the name a rendered ExternalSecret (`spec.target.name`) or Certificate (`spec.secretName`) writes, which that controller did not write for Bastion's object (no owner reference to that ExternalSecret, no `cert-manager.io/certificate-name` annotation naming that Certificate); the External Secrets Operator or cert-manager would overwrite it | remove or rename that Secret, or deploy to another namespace. If it was written for Bastion's ExternalSecret and that ExternalSecret was just deleted, wait for the garbage collector and deploy again |
| BST-5308 | the coordination Lease `bastion.<stack>.<env>` | another controller or tool uses that name: check it, then remove or rename it yourself, or deploy to another namespace. `--force-unlock` does not take it over |

The `preflight` step runs these checks before anything is changed. The rendered `deploy.sh`
checks the namespace, the Helm releases, the resources ConfigMap, ExternalSecrets, Certificates
and the Secrets those write in the same way and stops with the same codes (BST-5302, BST-5304,
BST-5305, BST-5306) before changing anything; it lists each release again right before its
`helm upgrade --install`, and a `helm list` that fails stops it. In `destroy`, a Helm release of
the target's names without the labels (in any state `helm list` shows) fails the target with
BST-5302 before anything of it is removed: that release's pods may use the PersistentVolumeClaims,
Secrets and ConfigMap destroy would delete. Uninstall, rename or move that release yourself once
nothing needs it, then run destroy again. `destroy` leaves other objects
without the labels in place and reports them `skipped`; with `--delete-data` it also keeps a
namespace Bastion created when that namespace still holds any object without the labels, because
deleting the namespace would delete them.

`destroy` labels a Certificate's Secret as Bastion's before deleting the Certificate, so a failed
`kubectl label` (for example no `patch` permission on Secrets) keeps both, and a Secret whose
delete failed is removed by the next `destroy`. A Secret reported `skipped` as `issued for
Certificate ..., which no longer exists` was left by a Certificate deleted outside Bastion (or by
an earlier build): check it and delete it yourself.

Two targets with the same context and namespace are refused at validation (BST-3066): their Helm
release names would collide.

## Docker Compose networks

### `invalid pool request: Pool overlaps with other one on this address space` (BST-6004), BST-3084 or BST-3085

Each Compose project gets a private bridge network, and Docker refuses to create one whose address
range overlaps an existing network. Bastion gives each project its own default range,
`10.231.<n>.0/24` with `n` derived from the Compose project name, so different stacks and
environments normally differ; two names can still map to the same range (1 in 256), and a network
created outside Bastion can use it. `validate` reports overlapping targets of one stack (BST-3084
within an environment, BST-3085 across environments). In every case set
`compose.networkSubnet` on one target to a range nothing else on that Docker host uses (for example
`10.232.0.0/24`; `docker network inspect $(docker network ls -q) --format '{{.Name}}
{{range .IPAM.Config}}{{.Subnet}}{{end}}'` lists what is taken), re-lock and deploy again. A failed
`up` may leave the project's volumes behind; `ferrum-bastion destroy` removes what Bastion owns.

### BST-6016: the project network has another subnet

The project's network already exists on another range than the one rendered for it: it was created
before Bastion derived a range per project (all projects used `10.231.0.0/24`), or
`compose.networkSubnet` changed. Docker Compose can keep using the existing network while Edge would
allow its admin API from the new range, so `deploy` stops before `docker compose up`. To keep the
network, set `compose.networkSubnet` to the subnet the error names (for example `10.231.0.0/24`),
re-lock and deploy. To move to the new range, run `ferrum-bastion destroy` for the target (volumes
are kept unless you pass `--delete-data`), then deploy again.

## Docker Compose ownership

### `Compose project <project> holds objects not created by Bastion` (BST-5307)

`docker compose up` and `down` act on every container, network and volume of a project name, so
Bastion runs them only when everything in the project carries its ownership labels for this
stack and environment (`com.ferrumedge.bastion.stack`, `.environment`, `.ownership=managed`). A
network or volume named `<project>_*` without any Compose project label counts too, and so does
one whose name is exactly a name the project's Compose files resolve to (`<project>_<key>` or an
explicit `name:`), even when it carries another Compose project's label (shown as
`Compose project <other>` in the message): Compose would use it, and `down --volumes` would
delete it. The message names the first objects without them. Usually another deployment, or
a project started by hand, uses the same name (an explicit `compose.projectName`). Set
`compose.projectName` on this target to a name nothing else uses, or, after checking what that
project is, remove it yourself (`docker compose --project-name <project> down`). Deploy refuses
with exit 5; destroy removes nothing for that target and reports it `failed`.

`COMPOSE_FILE`, `COMPOSE_PROFILES` and other `COMPOSE_*` variables exported in your shell or CI
job do not reach `docker compose` when Bastion runs it: the rendered `bastion.env` alone selects
the Compose files and profiles, so that the check above and Compose read the same model.
Likewise `HELM_KUBEAPISERVER`, `HELM_KUBETOKEN`, `HELM_KUBECONTEXT`, the other `HELM_KUBE*`
variables, `HELM_NAMESPACE` and `HELM_DRIVER` do not reach helm: a Kubernetes target's cluster
comes from its `kubernetes.context` and kubeconfig (`kubernetes.kubeconfig`, else `KUBECONFIG`),
the same for helm and kubectl.

## Destroy

### `<target> has managed infrastructure: ... destroy needs --delete-data` (BST-5203, exit 5)

```text
error[BST-5203]: eu-west-1 has managed infrastructure: destroying it removes the whole blueprint, including any database and disks it holds, so destroy needs --delete-data; nothing was removed
  hint: pass --delete-data to destroy the blueprint, or --target to destroy only other targets
```

`destroy` removes managed infrastructure (`infrastructure.ownership: managed`) with
`tofu plan -destroy` and `apply`, which take the whole blueprint: any database, disks and load
balancer it created go with it. There is no variant that keeps the data, so `destroy` refuses
before it asks for confirmation or removes anything, in any environment. Pass `--delete-data` to
destroy the blueprint, or `--target <name>` to destroy only targets without managed
infrastructure. Infrastructure with `ownership: existing` is never touched.

### `infrastructure (<provider>): not destroyed` (BST-5309, exit 4)

The target's application teardown left something in place although it is still there: a
Secret, ConfigMap, ExternalSecret or Certificate of Bastion's names without this stack
environment's ownership labels (reported `skipped`), or one whose ownership or Secret origin could
not be read (reported `failed`). The message names them. (A Helm release without the labels stops
the whole target earlier, BST-5302.) What uses such an object may still run on the target's
managed infrastructure (on the blueprint's database, for example), so `destroy` neither plans nor applies the infrastructure
destroy, and the run is `partial`. Check what was left: remove it yourself, or move it off this
infrastructure, once nothing needs it; for an unreadable one, fix the permission or API error.
Then run destroy again.

### `the selected state belongs to another stack, environment or target` (BST-5204) or `the owner of the selected state cannot be established` (BST-5205)

Before it applies a destroy plan, `destroy` checks that the state `infrastructure.backend`
selects is this target's own: the blueprint's ownership output (`labels` or `tags`) must name
the stack, environment and target (`bastion-target`, the target name as a label), and no resource
to delete may be tagged for another one.
The target's destroy is then `failed` and nothing is destroyed. Check the backend's bucket, key
or prefix: a staging stack pointed at production's state key, or one target pointed at
another's, is the case this guards against.
BST-5205 means the state has no ownership output and no deleted resource carries ownership
tags; inspect it with `tofu state list` in the target's working directory before removing
anything by hand.

`provision` and `apply` check their saved plan the same way before `tofu apply`: the target's
`infra-apply` step is `failed` with BST-5204 when the state's ownership output, a resource it
holds, or a resource the plan would update, replace or delete is tagged for another stack,
environment or target (a second stack file whose backend points at this state key, for
example). Nothing is applied and the saved plan is removed. Point the backend at this target's
own state and run `provision` again. With BST-5205 the state holds resources but nothing
identifies its owner, and the plan would change them: inspect it with `tofu state list` and
`tofu state show` before deciding whose it is.

### `no state found ...` (BST-6301), `the destroy plan deletes nothing ...` (BST-6302), or `state still holds ...` (BST-6303)

- BST-6301: local state whose file is gone (checked against the effective `backend.tf` in the
  OpenTofu working directory, or against OpenTofu's initialized `.terraform/terraform.tfstate`
  when `backend "local"` uses HCL interpolation — e.g. a discarded CI workspace or another
  `--state-dir`), while the history records a succeeded `provision` or `apply` that no destroy
  undid.
- BST-6302: any backend, whose destroy plan deletes nothing after such a provision.
- BST-6303: after `tofu apply` of the destroy plan, `tofu state list` still lists managed resources
  (or failed to read state). Bastion keeps the render directory, local `terraform.tfstate` and the
  target's deployment record so nothing is orphaned. A succeeded `tofu apply` is journaled as
  `<target>/infra-destroy-apply` bound to the SHA-256 of the actual rendered `backend.tf` (or local
  state path), provider, blueprint, and workspace, so retrying `destroy` against the same backend
  after a transient state-read error verifies the empty state directly without tripping BST-6302.

Destroy reports the target `failed` and applies nothing (for BST-6301/6302) or keeps local state
(for BST-6303), because resources may still exist. Check that `infrastructure.backend` (bucket, key
or prefix) selects the state the target was provisioned with, and that you run from the state
directory that provisioned it. For BST-6303, inspect `tofu state list` in the preserved render
directory and re-run `destroy`. If resources were removed outside Bastion (BST-6301/6302),
provision the target again and destroy it.

A destroy undoes the provision once the target's infrastructure destroy succeeded, even if the
destroy failed for another target. An empty plan without such a provision in the history (a
fresh state directory) is not an error: there is nothing to destroy.

### `ansible-playbook ...` did not complete on all recorded VM hosts (BST-6015)

`deploy` (`identify.yml` then `site.yml`), `verify` (`verify.yml`, reported under BST-7001), and
`destroy` (`remove.yml`, BST-6015) refuse an incomplete, mismatched, or tag-filtered Ansible run:
inherited `ANSIBLE_RUN_TAGS`, `ANSIBLE_SKIP_TAGS`, `ANSIBLE_LIMIT` and `ANSIBLE_CHECK` are
stripped, every playbook asserts that at least one Ferrum group has a host, that every targeted
host belongs to `bastion_allowed_hosts` with its expected `host_id` BEFORE mutating or removing
anything, and emits an untagged `BASTION_PLAYBOOK_COMPLETE` marker per host. The CLI persists
`vmHostIds` from read-only `identify.yml` before `site.yml` runs and verifies both the marker and
`PLAY RECAP` for every host recorded in `DeploymentRecord.vmHosts`. On `destroy`, a zero-host,
partial, or identity-mismatched removal (including removing inline `vm.hosts` on a previously
deployed VM target with managed infrastructure) skips managed-infrastructure teardown and keeps the
deployment record so a broken or shrunk inventory cannot delete a backing database while live hosts
keep running. Fix the inventory, pass `--retire-vm-host <host>` for decommissioned hosts, or pass
`--accept-vm-host-id <host>` for a VM intentionally rebuilt under the same alias, and re-run.

### `owned Secrets ... disagree on generated secret ...` (BST-6113)

Before updating any Kubernetes Secret, Bastion reads existing owned Secrets in the namespace that
carry Bastion-generated credentials (`edgeAdminJwt`, `postgresPassword`,
`foundryOidcCookieSecret`, Nexus `secret-key`, etc.) so a fresh runner without `.bastion/secrets/`
reuses the live cluster values instead of splitting shared credentials across Secrets. BST-6113
fires before any Secret is updated if an owned Secret cannot be read, if a previously deployed
Secret or generated key (tracked via `DeploymentRecord.kubernetes.secretKeys`, the
`bastion.ferrumedge.com/managed-keys` annotation, or cluster-side prior-use evidence such as the
durable `ferrum-nexus-key-marker` ConfigMap and `DeploymentRecord.kubernetes.secretFingerprints`
(non-secret SHA-256 value fingerprints of the actually deployed credentials so a local
`.bastion/secrets/generated.env` from a different target is refused even if key names were
recorded), `ferrum-nexus-db`, or a surviving `ferrum-nexus` /
`ferrum-postgres` Helm release or PVC (matched by `app.kubernetes.io/instance` label or expected
claim name independent of labels, e.g. snapshot-restored `data-ferrum-postgres-0` or
`ferrum-nexus-data`) on a fresh runner — checked both when a Secret is absent and
when an owned Secret exists with omitted `.data`, an empty value, or a missing key without the
`managed-keys` annotation) is missing and
unrecoverable from other owned Secrets or fingerprint-verified local `.bastion/secrets/generated.env`, or
if existing copies diverge. A data-keeping Kubernetes `destroy` (without `--delete-data`) backfills
`ferrum-nexus-key-marker` on legacy pre-marker clusters (checking `ferrum-nexus`,
`ferrum-nexus-credentials`, and `ferrum-nexus-db` even if the stack later dropped Nexus or its key
declaration) before uninstalling `ferrum-nexus` and preserves
`ferrum-nexus-credentials` (plus `ferrum-nexus-key-marker`) and `ferrum-postgres-credentials` (plus
owned managed-DB URL Secrets `ferrum-edge-db` / `ferrum-nexus-db` as fallback copies of
`postgresPassword` whenever `ferrum-postgres-credentials` is absent or lacks a non-empty
`postgres-password` key) alongside their kept data; `destroy --delete-data` verifies post-delete
that no `ferrum-nexus` or `ferrum-postgres` PVC survives independent of ownership labels, preserves
those Secrets (including `ferrum-nexus-credentials` and its marker when a backing PostgreSQL PVC
survives), the marker, and the namespace whenever PVC deletion fails, an unowned/restored PVC
remains, or Nexus used a referenced external database (or unknown legacy storage tracked in
`DeploymentRecord.kubernetes.nexusStorage` even if the stack later edits Nexus's database or drops
Nexus; keeping credentials solely for a referenced external Nexus DB protects the namespace without
blocking managed database blueprint teardown with BST-5309; delete `ferrum-nexus-credentials` and
`ferrum-nexus-key-marker` manually once the external Nexus schema is dropped). Restore the missing
Secret or key from backup, run from the state directory that deployed this target and holds its
`.bastion/secrets/generated.env`, or align the divergent Secret in the namespace and re-run
`deploy`.

### `infrastructure (<provider>): not destroyed`: the application teardown failed

Destroy removes a target's application before its managed infrastructure. When a step of that
teardown failed (`helm uninstall`, the Ansible removal, `docker compose down`, or an ownership
read), the workloads may still run on that infrastructure, so destroy keeps it and reports it
`skipped`; the run exits 4 or 1. Fix the failure the target's other actions report, then run
`destroy` again: it removes the rest of the application, then the infrastructure.

### `target <name> runs at ... but the stack now names ...` (BST-5207, exit 5)

`deploy`, `apply` and `provision` compare the stack with the target's deployment record
(`.bastion/deployments/<stack>/<env>/<target>.json`) before they change anything. The record says
what this stack environment may have running on the target: each of those commands writes it
before its first step, failed attempts included. A different Compose project, kube context, namespace or VM inventory file (`deploy`,
`apply`), or another infrastructure provider or blueprint (`provision`, `apply`), would start a
second deployment beside the first. The record would then name only the second, and no destroy
would reach the first. To move a target:

1. Keep the stack as it was deployed (or check out that version) and run `destroy` for the target.
2. Change the names in the stack and deploy.

If the old deployment no longer exists (removed by hand, or a kube context only renamed), remove
the record file the hint names, then deploy.

When no deployment of the target has succeeded, the record is that of the run that set out to
deploy it (its `pendingRun`), and the message says `no deployment of target <name> has
succeeded, but run <id> set out to deploy it at ...`. That run may have installed something (a
Helm release, Secrets, a Compose project) before it failed. Destroy the target with the stack as
that run had it, then deploy the new names. The check is fail-closed: a run that created nothing
(it failed at its read-only preflight, or its infrastructure plan was not confirmed) leaves such
a record too, and other names stay refused until a destroy removes the record. If you know the
run created nothing, remove the record file and the deployed render directory the hint names
instead (without a record the render is compared). A state directory written before attempts were
recorded has no record for such a target, only the render; the message then says `its last
attempt was rendered for ...`, and the hint names the render directory.

A destroy without `--delete-data` keeps the target's data (Compose volumes, PersistentVolumeClaims
and a namespace Bastion created, VM data directories) and keeps its record, which then says
`holds data that destroy run ... kept`. Deploying under other names would leave that data with
nothing that tracks it. Run `destroy --delete-data` with the stack as it was deployed to remove
the data, then deploy the new names; or, to keep the data where it is without Bastion tracking
it, remove the record file.

### `target <name> was deployed to ... but the stack now names ...` (BST-5206, exit 5)

`destroy` removes what the stack names now: the Compose project, the kube context and
namespace, the VM inventory file, the infrastructure blueprint. Each target's deployment record
holds those values as `identity` in `.bastion/deployments/<stack>/<env>/<target>.json`. Every
deployment writes it before its first step (marked `pendingRun`) and again once every step of
the target succeeded, so a deployment that failed (at its preflight or at any step) leaves a
record of what may run there: that of the last successful deployment, with what the attempt may
have added. A target without a record (a state directory written before attempts were recorded)
is compared with the render of its last attempt
(`.bastion/deployed/<stack>/<env>/<target>/bastion.render.json`).
When the stack names something else, a destroy would look in the wrong place, find nothing,
and report success while the deployment keeps running, so it refuses before it asks for
confirmation. Restore the values the message shows as deployed (or check out the stack as it
was deployed), run `destroy`, then change them. Destroy then renders the target again from the
restored stack when a failed deployment left a render for other names.

Each record also lists the Helm releases, Secrets, ConfigMap and `manifests/` objects the
target's deployments may have installed (each run adds what it may install before its first
step), including those the stack has since dropped (a deployment never removes them). Destroy removes those as well, after checking their ownership labels, so
dropping a component from the stack does not hide it from destroy. The record keeps them only
while the kube context and namespace stay the same.

`deploy` refuses other names than the record's, or without a record than the last attempt's
render (BST-5207, above), so a deployment attempt under the new names exists only if its record
(and render) was removed by hand: anything it created there (a Compose project, objects in
another namespace) must then be removed by hand too.

The same code refuses:
- a deployed render that records no identity, without a deployment record (written by an older
  build): deploy again with this version first;
- a destroy of the whole environment while the state directory holds a deployment of a target
  the stack no longer has: destroy that target with the stack as it was, or pass `--target` for
  the others. If that deployment is gone, remove its record and its deployed directory. A target
  that a destroy (targeted or not) removed without a failed action leaves no deployed directory
  (a later `provision` renders only targets with managed infrastructure, so it brings none
  back), and with `--delete-data` no record, so retiring a target is: `destroy --target <name>
  --delete-data`, then remove it from the stack. Without `--delete-data` its record stays for the
  data it kept, and this check names the target until that data is removed (or its record is).

### `target <name> was deployed to the cluster whose kube-system namespace has uid ...` (BST-5207, BST-5206)

A Kubernetes target's deployment record names the cluster it went to: the uid of the cluster's
`kube-system` namespace (`clusterUid`), not only the kube context, because the same context name
in another kubeconfig can reach another cluster. `deploy` and `apply` refuse before they change
anything (BST-5207, exit 5), and `destroy` removes nothing for the target and reports it `failed`
(BST-5206), when the context now reaches another cluster or the cluster cannot be identified
(`kubectl get namespace kube-system` failed: unreachable, or RBAC without `get` on that
namespace). Point `kubernetes.kubeconfig` or `KUBECONFIG` at the kubeconfig the target was
deployed with and run the command again. If that cluster no longer exists, remove the record file
the hint names. The record is written before a deployment's first step, so this holds for a
first deployment that failed as well. A destroy without `--delete-data` keeps the cluster in the
record of the data it kept, and records it when the record had none and it can be read.

### `targets <a> (kube context ...) and <b> (kube context ...) reach the same namespace ... of the same cluster` (BST-5210, exit 5)

Two Kubernetes targets of one environment use the same Helm release names, Secret names and
ownership labels, so in one namespace of one cluster they would install over each other, and a
destroy of either would remove what the other runs. Validation refuses two targets with the same
kube context and namespace (BST-3066), but two context names (in one kubeconfig, or the same name
in two kubeconfigs) can reach one cluster. `deploy`, `apply` and `destroy` read each Kubernetes
target's cluster uid (its `kube-system` namespace) before they change or remove anything, and
refuse when two selected targets reach the same cluster and namespace, or when a selected target
(including an unrecorded target in `destroy --target`) uses a namespace that an unselected sibling
target of the environment also has deployment evidence for. On `destroy --target`, an unselected
sibling is cleared as distinct only by its deployment-time recorded `clusterUid` (an unbound
sibling or unreadable selected uid fails closed with BST-5210; select all same-namespace targets
together or run a whole-environment `destroy`, which proceeds when uids are unreadable because all
selected targets are being destroyed). Nothing is changed or removed.

Give each target its own namespace (or cluster), or keep one of them. If the other target no
longer runs there, destroy it first (with the stack as it was deployed), or remove its record
file the hint names.

The check needs the uid: where a cluster cannot be identified (RBAC without `get` on the
`kube-system` namespace), or a record of an older build names no `clusterUid`, `deploy` and `apply`
fail closed with BST-5210 whenever a selected target shares a namespace with another selected
target or a recorded deployment and distinct cluster UIDs cannot be proven. When the target's own
record names a uid that cannot be read now, the refusal is BST-5207 (above). Grant `get` on
`kube-system` to the deploying identity so distinct clusters can be verified.

### `namespace <ns> is already bound to target '...'` / `holds legacy untargeted Bastion resources` (BST-5210, exit 5)

To prevent two independent checkouts or state directories from overwriting or destroying each
other's workloads in the same Kubernetes namespace, Bastion (and the rendered standalone `deploy.sh`
script) coordinates on the stack environment's deployment Lease (`bastion.<stack>.<env>`) and
persists a Bastion-labelled ConfigMap `ferrum-bastion-target` (`data.target: <target-name>`, plus
non-secret `nexusEsoFingerprint` / `nexusEsoRef` for ESO-backed Nexus deployments) in the target
namespace, keeping it across data-keeping destroys until a full `--delete-data` teardown removes
all data, referenced-DB provenance, and credentials. Both the CLI (`deploy`, `apply`, `destroy`)
and rendered standalone `deploy.sh`/`uninstall.sh` refuse before any mutation if
`ferrum-bastion-target` carries another target name, lacks Bastion ownership labels (BST-5304), or
is absent while owned resources already exist without prior local application state for that target.

Recovery:
- **Moving from an older pre-binding Bastion CLI or standalone `deploy.sh` Helm install to CI / CLI:**
  this recovery applies only when the namespace already holds Bastion-labelled Helm releases
  installed by an earlier `ferrum-bastion` build or standalone `deploy.sh`. Inspect the namespace
  to confirm it belongs to this target, then create `ConfigMap/ferrum-bastion-target` carrying this
  stack environment's ownership labels (`bastion.ferrumedge.com/stack`,
  `bastion.ferrumedge.com/environment`, `bastion.ferrumedge.com/ownership=managed`) and
  `data.target=<target>` (or re-run the rendered `deploy.sh` once with
  `BASTION_ADOPT_TARGET_BINDING=1`).
- **Moving from Argo CD / GitOps to the CLI:** creating `ferrum-bastion-target` alone does **not**
  adopt Argo-managed workloads, because Argo CD renders Helm charts with `helm template` and leaves
  no Helm release records (so `helm upgrade --install` conflicts with existing Deployments and
  Services). Either continue managing workloads through GitOps, or perform a deliberate cutover:
  detach or delete the `ApplicationSet` (with `preserveResourcesOnDeletion: true` keeping live
  resources intact), protect persistent PVCs and Secrets, delete the non-Helm workload objects, and
  install with `ferrum-bastion deploy`.
- **Intentional target rename:** a regular `destroy` (without `--delete-data`) retains both
  `<state>/deployments/<stack>/<env>/<old>.json` and `ConfigMap/<ns>/ferrum-bastion-target`, so
  redeploying under a new target name still triggers `BST-5210`. Either remove the old target
  completely first with `ferrum-bastion destroy --env <env> --target <old> --confirm <env> --delete-data`
  (when no retained PVCs or referenced Nexus database keep the binding) and redeploy under the new
  name, or — **for targets without managed infrastructure (`infrastructure.ownership: managed`)**
  with preserved workloads or retained data — verify no other target uses the namespace and migrate
  all three together:
  1. Update `ConfigMap/<ns>/ferrum-bastion-target` `.data.target` from `<old>` to `<new>`.
  2. Rename `<state>/deployments/<stack>/<env>/<old>.json` to `<new>.json` **and** update the
     embedded `"target"` JSON field inside that file to `"<new>"` (otherwise the next deploy writes
     back to `<old>.json` and trips sibling checks again).
  3. Rename `<state>/deployed/<stack>/<env>/<old>` to `<state>/deployed/<stack>/<env>/<new>` (if
     present), then re-run `ferrum-bastion deploy` so rendered metadata matches `<new>`.

  Targets with **managed cloud infrastructure** (for example `aws-rds-postgres` or `aws-vm-fleet`)
  also bind `bastion-target=<old>` in Terraform/OpenTofu state outputs and cloud resource tags;
  the in-place rename above does **not** migrate cloud infrastructure ownership. For those targets,
  either destroy and recreate under the new target name with `--delete-data`, or perform a separate
  Terraform/OpenTofu state and cloud tag migration before updating the target name in
  `ferrum-stack.yaml`.
- **Two distinct targets:** give each target its own namespace, or destroy the existing target first
  with `--delete-data`.

### Compose daemon ID / target label mismatch (`BST-5307`, exit 5)

Compose deployments label containers, networks, and volumes with
`com.ferrumedge.bastion.target=<target>` (via `BASTION_TARGET` in `bastion.env`) and record the
creating Docker daemon's ID (`docker info --format '{{.ID}}'`) in `DeploymentRecord.composeDaemonId`.
Bastion refuses (`BST-5307`) before running `up` or `down` if an object carries another target's
label, or if legacy untargeted objects exist on a different Docker daemon (for example after
changing `DOCKER_HOST` or the active Docker context) or without prior local target state. Point
Docker back to the original daemon or remove the conflicting project first.

### `deployment record ... cannot be read`, or `... is of ..., not of ...` (BST-5013, exit 1)

A file under `.bastion/deployments/<stack>/<env>/` is not a deployment record (truncated, or
edited by hand), or it is the record of another stack, environment or target (copied or restored
into the wrong place). Deploy, destroy and status stop rather than guess what runs or act on what
another environment runs. Restore the target's own record from a backup of the state directory.
Without one, check what is running, move the file away and deploy the target again.

### Retiring or replacing a VM host (`BST-6015`, `BST-5014`)

Bastion records every VM inventory host it deploys to in `DeploymentRecord.vmHosts` along with its
machine identity in `vmHostIds` (verified before mutation via read-only `identify.yml`, with
`--limit`, `bastion_allowed_hosts`, and `bastion_expected_host_ids` enforced in `site.yml` and
`remove.yml`) and requires `verify` and `destroy` to cover every recorded host and match its
recorded machine identity.

- **Decommissioning a removed host:**
  1. Remove the host from inline `vm.hosts` or your external `vm.inventoryFile`.
  2. Pass `--retire-vm-host <host>` (repeatable) to `ferrum-bastion deploy`, `apply`, or `destroy`.
  Bastion refuses `--retire-vm-host` with `BST-5014` if the host is still present in the active
  inline or external inventory. On `destroy`, retiring dead inline hosts pins `remove.yml` to the
  remaining hosts so dead hosts in preserved `inventory.yml` are not contacted; if every recorded
  host is explicitly retired and no active hosts remain, Bastion skips `remove.yml` and proceeds to
  tear down managed infrastructure (keeping `vmHosts` in the record until teardown finishes cleanly
  so transient infrastructure failures can be retried with the same flag). Removing inline
  `vm.hosts` on a previously deployed VM target with managed infrastructure is refused with
  `BST-6015` until every recorded host is explicitly retired.
- **Rebuilding a VM in place under the same inventory alias:**
  Pass `--accept-vm-host-id <host>` (repeatable) to `ferrum-bastion deploy`, `apply`, or `destroy`
  to acknowledge the replacement machine's new `host_id` and record it before mutation. A failed
  adoption attempt leaves the previous `vmHostIds` binding intact on disk, and a data-keeping
  `destroy` retains the observed replacement `host_id` in the kept-data record.

### `namespace <ns>: left in place, its remaining objects could not be listed`

Before `destroy --delete-data` deletes a namespace Bastion created, it lists every object in it,
of every namespaced resource type the API server reports (`kubectl api-resources --verbs=list
--namespaced`), and keeps the namespace when any object lacks the stack environment's labels. If
the discovery or one of those listings fails, it cannot know what the namespace holds, so it keeps
the namespace and reports the target `failed` (exit 4); everything else of the target was already
removed. Common causes:

- the deploying identity may not `list` some resource type in that namespace (custom resources
  included): grant `list` on all of them in that namespace, or delete the namespace yourself after
  checking it;
- an aggregated API is registered but does not answer (`unable to retrieve the complete list of
  server APIs`): fix or remove that APIService (`kubectl get apiservices`), then run destroy
  again.

Objects whose owner was just deleted (ReplicaSets, Pods, ControllerRevisions, EndpointSlices and
Endpoints of Bastion's own workloads) are left to the garbage collector for up to 30 seconds; if
one is still there after that, it is named and the namespace is kept. Run destroy again.

That listing is one API request per resource type, so an object another writer creates during it
(in a type already listed) or before the delete is deleted with the namespace. Stop every other
writer to the namespace for the whole `destroy --delete-data`, or set
`kubernetes.createNamespace: false` to keep the namespace.

### `namespace <ns>: left in place: kubernetes.createNamespace is false`

A deployment of this stack environment created the namespace, but the stack now sets
`kubernetes.createNamespace: false`, so `destroy --delete-data` removed Bastion's objects in it
and left the namespace. Delete it yourself once nothing else uses it, or set `createNamespace`
back to `true` (the default) and destroy again.

## Protected environments (exit 5)

| Code | Refusal | What to do |
|---|---|---|
| BST-5101 | deploying needs confirmation | pass `--confirm <env>`, or type the environment name at the prompt |
| BST-5102 | outside the maintenance window | wait for the window, or pass `--ignore-maintenance-window` |
| BST-5103 | promotion: the latest run that changed a target of the source environment is not a deployment of this lock that deployed and verified it: none recorded, another lock, a run that does not record the target's own deployment and verify steps as succeeded, a later `provision` or `destroy`, or a run that started on the target and never recorded its end (killed or cut off; the message names each target) | deploy (or, for a VM fleet whose blueprint installs Edge, `apply`) the same lock to every target of the `promotesFrom` environment first, from the same state directory |
| BST-4003 | `--update-lock` | run `ferrum-bastion lock` and commit the change |
| BST-5104 | infrastructure apply needs confirmation (outside protected environments, after the plan; a protected environment asks before the plan, BST-5101) | review the plan, then pass `--yes` (or `--confirm <env>`) |
| BST-5105 | the saved infrastructure plan destroys or replaces resources | review the plan, then confirm interactively or pass `--allow-destroy` (current source) |
| BST-5106 | experimental components | pass `--allow-experimental` (current source) |
| BST-5201, BST-5202 | `destroy` | pass `--confirm <env>` and, for protected environments, `--allow-protected` |

Non-interactive runs (`--non-interactive`, `CI=true`, or no terminal) never prompt; they fail
with exit 5 instead.

## Reporting a problem

Include the output of `ferrum-bastion --version`, the command with `-v`, the exit code, and the
relevant part of `ferrum-stack.yaml` with secret values removed. Do not include `.bastion/`
(it holds generated secrets), Terraform state or rendered Kubernetes Secrets. Report security
problems privately as described in [`SECURITY.md`](../../SECURITY.md).
