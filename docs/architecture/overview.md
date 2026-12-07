# Architecture overview

Ferrum Bastion turns one declarative file, `ferrum-stack.yaml`, into a working, integrated Ferrum
deployment on infrastructure the customer already operates, using native tools the customer already
knows. It is a **compiler and orchestrator**, not a runtime: nothing from Bastion runs next to the
deployed products.

```mermaid
flowchart LR
  subgraph Inputs["Customer-owned inputs"]
    S["ferrum-stack.yaml<br/>(products, profile, environments, targets, secret refs)"]
    L["ferrum-stack.lock<br/>(exact digests, sha256, commits)"]
  end
  subgraph Bastion["ferrum-bastion CLI (stateless binary)"]
    V["validate<br/>schema + semantic rules"]
    C["catalog<br/>suite releases, products, providers"]
    R["render<br/>deterministic native parameters"]
    P["plan<br/>ordered, ownership-tagged steps"]
    X["execute<br/>bounded, locked, audited"]
  end
  subgraph Native["Native tools (customer-visible artifacts)"]
    TF["OpenTofu / Terraform<br/>blueprints + tfvars"]
    H["Helm<br/>vendored upstream + bridge charts"]
    A["Ansible<br/>roles + inventory"]
    DC["Docker Compose<br/>bundle + env"]
  end
  subgraph Targets["Customer infrastructure"]
    K8S["Kubernetes<br/>(EKS, AKS, GKE, any)"]
    VM["Linux VMs / bare metal"]
    HOST["Single Docker host"]
  end
  S --> V --> R --> P --> X
  C --> V
  C --> R
  L --> R
  X --> TF --> K8S & VM
  X --> H --> K8S
  X --> A --> VM
  X --> DC --> HOST
```

## Layers

| Layer | Lives in | Responsibility |
|---|---|---|
| Catalog | `catalog/` | Verified facts about every product version (images by digest, binaries by sha256, ports, health endpoints, secrets, migration rules), suite releases (compatible version sets), providers and their qualification status, pinned third-party images. |
| Specification | `schemas/`, `profiles/` | The `FerrumStack` schema and the deployment profiles that supply defaults. |
| Native bundles | `containers/`, `kubernetes/`, `ansible/`, `vm/`, `terraform/`, `cloud-native/` | Ordinary Compose files, Helm charts, Ansible roles, Terraform modules. Each works without Bastion and documents its parameters. |
| Integrations | `integrations/`, `gitops/`, `pipelines/` | Migration onboarding, Anvil acceptance, Alloy reference services, observability configs, GitForgeOps bootstrap, CI/CD pipelines. |
| CLI | `cli/` | Validation, locking, rendering, planning and execution over the native tools. |

## Product composition

```mermaid
flowchart TB
  subgraph Edge["Ferrum Edge (gateway)"]
    PX["proxy :8000/:8443 TCP<br/>:8443 UDP (HTTP/3)"]
    AD["admin API :9000/:9443<br/>/health /live /metrics"]
    CP["CP gRPC :50051<br/>(cp mode)"]
  end
  F["Ferrum Foundry<br/>admin UI (BFF)"] -- "HS256 admin JWT<br/>https" --> AD
  N["Ferrum Nexus<br/>developer portal"] -- "HS256 admin JWT<br/>same namespace" --> AD
  G["GitForgeOps<br/>(customer GitHub Actions)"] -- "owns gateway resources" --> AD
  DP["Edge data planes<br/>(dp mode, any region)"] -- "gRPC ConfigSync<br/>identical build" --> CP
  DB[("PostgreSQL / MySQL /<br/>SQLite / MongoDB")] --- Edge
  NDB[("Nexus database")] --- N
  AN["Anvil CLI<br/>acceptance tests"] -. "verify" .-> PX
  MG["ferrum-migrate"] -. "onboarding" .-> Edge
  AL["Alloy services"] -- "backend mTLS (SPIFFE)" --- PX
```

Integration facts Bastion enforces (all verified upstream; see `catalog/products/`):

- Foundry (`FERRUM_JWT_SECRET`), Nexus (`FERRUM_ADMIN_JWT_SECRET`) and GitForgeOps hold the same
  HS256 key as Edge's `FERRUM_ADMIN_JWT_SECRET`. Bastion stores it once and distributes it under each
  product's own variable name.
- Nexus' `FERRUM_NAMESPACE` must equal the namespace the serving Edge uses; Bastion derives it.
- Edge refuses non-loopback plaintext admin in `database`/`cp` mode without an allowlist; Foundry
  refuses a plaintext admin URL in production. Bastion therefore enables admin TLS on Kubernetes and
  uses a private network with an allowlist that includes loopback on single hosts.
- CP and every DP must run the identical Edge build. Upgrades are ordered CP first, then all DPs.
- Edge and Nexus migrations are forward-only; Nexus migrations require all Nexus instances stopped
  and a paired Edge + Nexus backup. Rollback of an application never implies a database downgrade.

## Execution model

1. **Load** the stack, apply profile defaults and environment inheritance, validate twice (before and
   after merging) against the schema, then apply semantic rules (BST-xxxx codes).
2. **Lock**: resolve exact artifacts from the selected suite release into `ferrum-stack.lock`.
3. **Render** per environment and target into `rendered/<stack>/<env>/<target>/` — deterministic, no
   secret values, with a README of native commands.
4. **Plan**: dependency-ordered steps with tool, arguments, ownership and destructive flags.
5. **Execute** with a deployment lock (local file + Kubernetes Lease), bounded concurrency, waves,
   halt-on-failure, maintenance windows, approval gates for protected environments, resumable runs and
   JSONL audit history in `.bastion/`.
6. **Verify** health endpoints (and Anvil acceptance suites when installed); write a deployment summary
   without credentials.

## Fleet orchestration

Environments contain targets (regions, clusters, VM groups). A rollout runs waves sequentially; targets
inside a wave run in parallel up to `maxParallel`. A failure stops new work in that environment
(`haltOnFailure`) and never triggers changes in other targets or environments. Protected environments
require explicit confirmation, honour maintenance windows, and can require promotion
(`promotesFrom`: every target of the previous environment must have been deployed and verified
with the same lock digest by the latest run that changed it).

## State and ownership

Bastion keeps no server-side state. Customer-owned state:

| State | Location |
|---|---|
| Desired state | `ferrum-stack.yaml`, `ferrum-stack.lock` (commit both) |
| Generated secret values (`generate`) | `.bastion/secrets/` (0700/0600; add `.bastion/` to your `.gitignore`) |
| Deployment history, runs, locks, summaries | `.bastion/` |
| Infrastructure state | the customer's Terraform/OpenTofu backend |
| Application state | product databases (Edge, Nexus) |

Ownership classes (`managed`, `referenced`, `external`) are recorded in labels/tags and in every plan;
destructive operations only ever touch `managed` resources (ADR-0005).

See also: [render contract](render-contract.md), [ADRs](../adr/README.md), [upstream gaps](../upstream-proposals.md).
