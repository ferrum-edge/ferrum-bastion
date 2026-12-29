# Threat model

Scope: the `ferrum-bastion` CLI, the native bundles it renders (Compose, Helm, Ansible, OpenTofu),
and the deployments they produce. The Ferrum products themselves have their own threat models in
their repositories.

## Assets

| Asset | Where it exists | Impact if disclosed or altered |
|---|---|---|
| Edge admin JWT key (shared HS256 key used by Edge, Foundry, Nexus, GitForgeOps) | Target secret store; product process environment or mounted file | Full control of gateway configuration. |
| CP/DP gRPC JWT key | Target secret store | Rogue data plane can receive configuration (including upstream credentials). |
| Database credentials and connection URLs | Target secret store; managed DB service; Terraform state (only where a provider cannot avoid it) | Read/write of all gateway or portal state. |
| TLS private keys (frontend, admin, CP/DP, generated evaluation CA) | Kubernetes Secrets, host files (0600), customer PKI | Impersonation of gateway or admin API. |
| Cloud and cluster credentials | Operator workstation / CI runner only (never stored by Bastion) | Infrastructure takeover; billable resource creation. |
| `ferrum-stack.yaml` and `ferrum-stack.lock` | Customer repository | Tampering changes what gets deployed (images, exposure). |
| Bastion history, run records, summaries | `.bastion/` on the operator machine | Disclosure of topology (no secret values by design). |

## Trust boundaries

1. Operator (or CI runner) ↔ Bastion CLI: the operator is trusted; inputs files are trusted only after
   schema and semantic validation.
2. Bastion CLI ↔ native tools (docker, helm, kubectl, ansible-playbook, tofu): invoked as child
   processes with argument vectors and explicit contexts; their output is untrusted text and is
   redacted before being shown or recorded.
3. Bastion ↔ artifact sources (registries, GitHub releases): untrusted networks; integrity comes from
   digests and sha256 values in the catalog and lockfile.
4. Deployed products ↔ their clients: governed by product configuration that Bastion renders (admin
   exposure, TLS, allowlists).

## Threats and mitigations

| # | Threat | Mitigation | Where enforced |
|---|---|---|---|
| T1 | Secret values leak into Git through rendered files, the lockfile or plans. | Secrets are references; render output contains only reference names; generated values live in a 0700/0600 local store under `.bastion/` (which the stack repository must git-ignore; the CLI writes no `.gitignore`) and, on Kubernetes, in Secrets. | ADR-0006; CLI secret handling; `.gitignore`; gitleaks in CI. |
| T2 | Secrets leak through process listings or CI logs. | Values never placed in argv; passed through files, environment of the child process or Kubernetes Secrets; captured output redacted before it is truncated, with each value registered as resolved, trimmed and base64-encoded; every report, error and progress line redacted again as printed (human and JSON). | CLI exec layer, `redact.rs`, `app.rs`. |
| T3 | Tampered or substituted image/binary. | Images by digest; binaries and archives by sha256; vendored charts with per-file sha256; signature metadata recorded in the catalog for verification with cosign where upstream signs. | `catalog/`, lockfile, `scripts/verify-vendored-charts.sh`, `make catalog-online`. |
| T4 | Admin API exposed to the internet. | Admin listeners stay private: loopback/private network on Compose and VMs with an allowlist; ClusterIP plus TLS on Kubernetes; Bastion never creates a public admin endpoint, and validation rejects one for protected environments. | Profiles, render contract, semantic validation. |
| T5 | Default or weak credentials in production. | No default passwords anywhere; generated secrets are random (≥ 32 bytes); protected environments refuse locally generated secrets for Compose/VM targets and require an external secret source. | Schema, semantic validation. |
| T6 | Accidental destruction of customer infrastructure or data. | Ownership classes; destroy acts only on `managed` resources of the named stack/environment, and only when the stack still names what each target may run (its deployment record, which every deployment writes before its first step with what it may create there, added to what earlier runs recorded, so a failed attempt, a first one included, is covered; BST-5206), and a deployment under other names than the recorded ones is refused, since it would leave the first deployment, or what a failed attempt created, running untracked (BST-5207; fail-closed: also after an attempt that created nothing, until its record is destroyed or removed), as is one beside the data a destroy without `--delete-data` kept, whose record stays until a destroy with `--delete-data` removes that data through it; a Kubernetes record names the cluster (the uid of its kube-system namespace), so the same context name reaching another cluster through another kubeconfig is refused by deploy and removes nothing in destroy (BST-5207/5206), and two targets whose kube contexts reach the same namespace of one cluster are refused by deploy and destroy (including an unrecorded target in `destroy --target`), so neither can install over or remove the other's releases (BST-5210; in `destroy --target`, an unselected same-namespace sibling without a deployment-time `clusterUid` binding or with an unreadable selected uid also fails closed with BST-5210, whereas a whole-environment `destroy` selecting both targets proceeds when uids are unreadable, and `deploy`/`apply`, which compare each selected target with the other selected ones and with the recorded deployments of the rest, refuse two that share a namespace whenever distinct cluster uids cannot be proven), and helm gets no `HELM_KUBE*` connection override, `HELM_NAMESPACE` or `HELM_DRIVER` of the caller's environment, so it reaches the cluster, namespace and release records kubectl reads; typed confirmation; protected environments need an extra flag; data deletion needs `--delete-data`. On Compose, `up` and `down` (which act on a whole project) run only when every container, network and volume of the project carries this stack environment's labels (BST-5307); a network or volume with a name the project's Compose files resolve to counts as the project's whatever Compose project label it carries, and Compose loads only the files the check read (no `COMPOSE_*` variable of the caller's environment reaches it). On Kubernetes, ownership is read from labels before every write or delete: a read-only preflight and every later step refuse a same-named namespace, Helm release, Secret, resources ConfigMap, ExternalSecret or Certificate without this stack environment's labels (BST-5301 to BST-5305; releases carry `helm --labels`) and a Secret an ExternalSecret or Certificate would write that its controller did not write for Bastion's object (BST-5306); the rendered standalone `deploy.sh` makes the same namespace, Helm release, resources ConfigMap, ExternalSecret, Certificate and Secret checks, lists each release again right before its `helm upgrade --install`, and creates absent ExternalSecrets, Certificates and the ConfigMap create-only before applying (a race between its checks and its server-side apply or upgrade of an object it just verified remains); and destroy uninstalls only releases `helm list --selector` returns (nothing when that listing fails, and nothing of the target at all while a release of its names exists without the labels, BST-5302, since that release may use the claims, Secrets and ConfigMap destroy would delete), deletes PVCs only of those, deletes other objects by name after a label check (others are reported `skipped`; an ExternalSecret's or Certificate's Secret only when its controller wrote it for that object, and a Certificate's Secret is given the ownership labels, at the resourceVersion that was checked, before the Certificate is deleted, so that evidence outlives it; an ExternalSecret or Certificate whose Secret cannot be read is not deleted), and deletes a namespace only while the stack has `kubernetes.createNamespace` and only when no object without the labels remains in it, of any namespaced type the API server can list (discovered with `kubectl api-resources`, custom resources included; a failed discovery or listing keeps the namespace), with the DELETE sent right after that listing (an object another writer creates from the start of the listing to the DELETE is a residual risk, below). In protected environments a saved infrastructure plan that destroys or replaces resources needs `--allow-destroy` or a second typed confirmation (BST-5105), and experimental components need `--allow-experimental` (BST-5106). A target's managed infrastructure is not destroyed while its application teardown failed or left an application object in place although it is still there (a release or object of Bastion's names without the ownership labels, or one whose ownership could not be read; BST-5309), since that workload may still use it. Infrastructure destroy applies its saved plan only after establishing from it that the selected state belongs to this stack and environment (the blueprint's ownership output and the deleted resources' tags, which name the stack, environment and target; BST-5204/5205), and two targets may not share a remote state (BST-3025). Provision and apply check their saved plan too, since a second stack file pointed at the same state key is invisible to BST-3025: a state whose ownership output or resources, or a changed resource whose tags, name another stack, environment or target is refused before `apply` (BST-5204), and a non-empty state with no ownership at all may only be added to, not changed (BST-5205). | ADR-0005; ADR-0009; CLI deploy and destroy. |
| T7 | Uncontrolled fan-out across a fleet (a bad change everywhere at once). | Waves, `maxParallel`, `haltOnFailure`, approvals for protected environments, promotion gates, deployment locks. | CLI orchestration. |
| T8 | Concurrent operators corrupt state. | Per-stack/environment lock (local lock file; Kubernetes Lease on clusters); Terraform backend locking. The Lease is taken atomically (`kubectl create`, or `kubectl replace` with the observed `resourceVersion` for an expired one), an unreadable Lease is never treated as free, a Lease of that name without this stack environment's ownership labels is never acquired, renewed or deleted, expired or not and with `--force-unlock` too (BST-5308), `deploy` and `destroy` both take it and renew it before every step (a lost Lease stops the run, BST-5002), and it is released, also after an interrupt, only when a fresh read shows the releasing run still holds it, with a DELETE whose precondition is the resourceVersion of that read (a run that took the Lease over in between keeps it). Per-environment names cannot collide across stacks (state paths `<stack>/<env>`, compose project `<stack>_<env>`, Lease `bastion.<stack>.<env>`). | CLI lock; blueprints. |
| T9 | Supply-chain compromise of Bastion itself. | Pinned GitHub Actions by SHA; `cargo deny`; SBOM, checksums and keyless signatures on releases; least-privilege workflow permissions. | `.github/workflows/`, `deny.toml`. |
| T10 | Over-privileged cloud identities. | Blueprints create narrowly scoped instance identities; each blueprint README lists the operator permissions it needs (derived from its resources, not yet tried on a real account); CI uses short-lived OIDC credentials. | `terraform/`, `docs/security/`. |
| T11 | Terraform state reveals secrets, or is lost. | Provider-managed secrets (e.g. RDS-managed master password) so passwords are not in state where avoidable; encrypted remote backends required for protected environments (validation BST-3094 for managed infrastructure). Local state lives in the Bastion state directory, which CI workspaces discard: `destroy` reports `failed` (BST-6301, resources may still exist) instead of success when the state file is gone although the history records a succeeded provision that no later destroy of the target's infrastructure undid, (any backend) when the destroy plan deletes nothing after such a provision (BST-6302), and after `tofu apply` when `tofu state list` still reports managed resources or fails (BST-6303, keeping local state and the deployment record). Inherited `TF_CLI_ARGS*`, `TF_WORKSPACE` and `TF_DATA_DIR` are stripped from child OpenTofu/Terraform subprocesses so a stray `-target` filter cannot narrow a full destroy. | ADR-0006, ADR-0008, blueprints, semantic validation, CLI runner & destroy. |
| T12 | Unauthorized load generation against production. | Anvil load tests require explicit enablement and bounds (duration, rate, concurrency) and refuse protected environments unless explicitly allowed. | Anvil integration. |
| T13 | Silent production cutover during migration. | Migration onboarding stops before traffic changes; cutover is a documented manual step. | Migration integration. |
| T14 | Telemetry or data exfiltration by tooling. | Bastion sends no telemetry and contacts only the registries, release URLs and targets the operator configures. | ADR-0001. |
| T15 | Stack values become code on the Ansible controller (`{{ lookup('pipe', ...) }}` in a host address or Edge setting). | Validation refuses `{{`, `{%` and `{#` in every stack value the VM render passes to the inventory or group_vars (BST-3018). | Semantic validation. |
| T16 | A hung tool keeps running after its timeout (a grandchild holding the output pipes). | Every external command runs in its own process group; on timeout the whole group is killed, and output pipes are abandoned after a grace period. An operator interrupt (SIGINT, SIGTERM or SIGHUP) is forwarded to the group exactly once (SIGINT, then SIGKILL after 60 s or a second interrupt) and no further step starts (BST-6005). Tools run without a terminal and cannot prompt: Ansible's ssh runs with `BatchMode=yes` and git with `GIT_TERMINAL_PROMPT=0`, so an unknown host key or a missing credential fails at once instead of hanging. | CLI runner; `cli/tests/interrupt.rs`. |

## Residual risks (customer responsibility)

- Secrets exist in clear text inside the target's secret store (Kubernetes Secrets are base64, not
  encrypted, unless the cluster encrypts etcd), in product process environments, in database
  backups and possibly in Terraform state. Protect these stores.
- The operator machine or CI runner holds cloud and cluster credentials while Bastion runs.
- Foundry and Nexus read secrets only from environment variables (upstream gap), visible to anyone
  who can inspect the container's environment.
- Evaluation components (bundled PostgreSQL, generated CA) are not production-grade.
- `destroy --delete-data` deletes a namespace Bastion created only after a listing of every
  listable namespaced type finds nothing without this stack environment's labels, and sends the
  DELETE as the very next call (the Lease is renewed before the listing). That listing is one
  API request per resource type, one after another, not a snapshot, and Kubernetes cannot fence
  other writers out of a namespace: an object another tool creates in that namespace from the
  start of the listing to the DELETE, in a type already listed, is deleted with it, and the
  deletion cannot be undone once issued. The window is the whole listing (dozens of requests on
  a cluster with many custom resource types), not one round trip. Only a namespace Bastion
  created (labels checked), only while the stack has `kubernetes.createNamespace`, and only
  `--delete-data` are affected: stop every other writer to that namespace for the whole destroy,
  or set `kubernetes.createNamespace: false` (Bastion then never deletes the namespace, also one
  an earlier deployment created).
- Two Kubernetes targets of one environment whose kube contexts are two names for one cluster are
  refused when they reach the same namespace (BST-5210). On `destroy --target`, an unselected
  same-namespace sibling with deployment evidence is cleared as distinct only by its recorded
  deployment-time `clusterUid` (a live probe never clears an unbound sibling, because its context
  could have been repointed), so an unbound sibling or unreadable selected uid fails closed with
  BST-5210. When both same-namespace targets are selected together in one `destroy` (e.g.
  whole-environment destroy) and either uid cannot be read, `destroy` proceeds because both
  targets were requested for removal. `deploy` and `apply` compare each selected target with the
  other selected ones and with the recorded deployments of the rest. They fail closed with BST-5210
  when two share a namespace and distinct cluster uids cannot be proven (with BST-5207 when a
  selected target's record names a uid that cannot be read now). So without `get` on
  `kube-system` give each target its own namespace, or grant the deploying identity that access.

See also: [shared responsibility](shared-responsibility.md), [secrets](secrets.md),
[hardening](hardening.md).
