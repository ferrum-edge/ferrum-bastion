# Getting started: Kubernetes (an existing cluster)

This guide deploys Ferrum Edge and Foundry into a Kubernetes cluster you already run, with nothing to
install in the cluster first ([quick start](#1-quick-start-a-basic-cluster)). It then builds the
environments others would use, with Nexus, from
[`examples/kubernetes-api-management`](../../examples/kubernetes-api-management/ferrum-stack.yaml).
Bastion does not create clusters. It installs Helm releases (the vendored upstream `ferrum-gateway`
chart and Bastion's bridge charts for Foundry, Nexus and an evaluation PostgreSQL) and the Secrets they
read.

What has been exercised: the Kubernetes bundle on a throwaway kind cluster
([`tests/e2e/kubernetes/RESULTS.md`](../../tests/e2e/kubernetes/RESULTS.md)) and the CLI against a
kind cluster (`tests/e2e/cli/kind.sh`, results in
[`tests/e2e/cli/RESULTS-kind.md`](../../tests/e2e/cli/RESULTS-kind.md); check its `Overall`
line, and see [measured results](../benchmarks.md#cli-on-kind)). Managed
Kubernetes services (EKS, AKS, GKE), cert-manager, Ingress, oauth2-proxy against a real identity
provider, a mixed TCP/UDP `LoadBalancer` Service, ExternalSecrets against real providers and Argo
CD/Flux syncs have not been exercised. The target's status is in
[`docs/matrices/providers.md`](../matrices/providers.md).

## Requirements

| Requirement | Source |
|---|---|
| Kubernetes 1.29 or later (the gateway chart's preStop hook uses the `sleep` action) | `catalog/providers.yaml` (`minimumKubernetes`), `kubernetes/README.md` |
| `kubectl` 1.29+ and `helm` 3.14+ on the machine running the CLI | `catalog/dependencies.yaml`; check with `ferrum-bastion doctor` |
| A kubeconfig context name for every target | the stack names it; Bastion never uses the current context |
| A default StorageClass, and nodes that can pull from Docker Hub | the evaluation PostgreSQL claims a volume; images are pinned by digest |

The quick start needs nothing else. `examples/kubernetes-api-management` also needs, in the cluster:

| Requirement | Why |
|---|---|
| A load-balancer implementation (a managed cluster's own, or one such as MetalLB) | `serviceType: LoadBalancer`. Without one the gateway's Service never gets an address, and the Helm release fails when its `--wait` times out |
| The Prometheus Operator's `ServiceMonitor` CRD (`monitoring.coreos.com/v1`) | `observability.prometheus.serviceMonitor: true`. Without the CRD Helm refuses the Edge release |
| An OIDC provider with a registered client | `foundry.oidc`: oauth2-proxy contacts the issuer when it starts |
| A container registry you can push to, and Docker with buildx on your machine | Nexus publishes no image |
| For `production`: External Secrets Operator with a `ClusterSecretStore` named `aws-secrets`, and an existing namespace `ferrum` | its `externalSecret` references and `createNamespace: false` |

To do without the first two, set `serviceType: ClusterIP` and remove the `observability` block.

Install the CLI first: [installation guide](installation.md). It leaves you in the extracted bundles
directory, where the commands below start.

## 1. Quick start: a basic cluster

```bash
cp -R examples/kubernetes-evaluation ~/ferrum-k8s-eval
cd ~/ferrum-k8s-eval
kubectl config get-contexts -o name
```

[`examples/kubernetes-evaluation`](../../examples/kubernetes-evaluation/ferrum-stack.yaml) runs Edge
(database mode, 2 replicas, admin API over TLS), Foundry and the evaluation PostgreSQL. Every Service
is `ClusterIP`. In `ferrum-stack.yaml`, replace `my-cluster` with one of the context names just listed,
then run (`plan` reads no cluster and shows every step):

```bash
ferrum-bastion validate
ferrum-bastion lock
ferrum-bastion plan --env evaluation
ferrum-bastion deploy --env evaluation
ferrum-bastion verify --env evaluation
ferrum-bastion status --env evaluation
```

`deploy` creates the namespace `ferrum-eval`. To reach the services from your machine, forward their
ports, with the same context name. Each command runs until you press Ctrl-C, so give each its own
terminal. Foundry is then at <http://127.0.0.1:3000>:

```bash
kubectl --context my-cluster -n ferrum-eval port-forward svc/ferrum-foundry 3000:80
```

and the gateway at <http://127.0.0.1:8000>:

```bash
kubectl --context my-cluster -n ferrum-eval port-forward svc/ferrum-edge-ferrum-gateway 8000:80
```

Foundry asks for a token: the value of `bff-auth-token` in the Secret `ferrum-foundry-credentials`. The
gateway has no routes yet. Bastion never writes gateway resources (ADR-0005); create them through
Foundry.

Remove everything, the database included (in the terminal where you deployed):

```bash
ferrum-bastion destroy --env evaluation --confirm evaluation --delete-data
```

This is not a production setup: Foundry uses static token authentication, which protected environments
refuse (BST-3011), and the database is a single pod. `tests/e2e/cli/kind-example.sh` runs exactly these
steps, port-forwards included, on a new kind cluster; the only change to the example is the context
name. [One run on one machine](../../tests/e2e/cli/RESULTS-kind-example.md) is recorded, on arm64; the
release workflow runs it again with the files it is about to release. No other kind of cluster has a
recorded run.

## 2. Start from the API management example

Go back to the extracted bundles directory (or the checkout) first; section 1 left you in
`~/ferrum-k8s-eval`. In that terminal, `cd "$OLDPWD"` does it.

```bash
cp -R examples/kubernetes-api-management ~/ferrum-k8s
cd ~/ferrum-k8s
```

The example (`profile: api-management`) declares:

- Edge in database mode, 2 replicas, admin API over TLS with a generated private CA
  (`products.edge.admin.tls.mode: generated`);
- Foundry with trusted-proxy authentication behind oauth2-proxy (`foundry.oidc`), 2 replicas;
- Nexus, one replica, from an image you build (section 4);
- `staging`: the evaluation PostgreSQL inside the namespace (profile default `ownership: managed`);
- `production`: `protected: true`, `promotesFrom: staging`, a maintenance window, `createNamespace:
  false`, and both databases `ownership: referenced` with URLs synced by External Secrets.

Edit the context names (`staging-eu-west`, `prod-eu-west`), namespaces, URLs, OIDC settings and
external secret keys to match your environment. Every value in the example is a placeholder.

## 3. Kube contexts are always explicit

`kubernetes.context` and `kubernetes.namespace` are required by the schema; a target without a
context fails validation (BST-1001, `"context" is a required property`). Every `kubectl` call gets
`--context` and every `helm` call gets `--kube-context`. Bastion never falls back to the
kubeconfig's current context. `kubernetes.kubeconfig` optionally names a kubeconfig file. Two
targets with the same context and namespace are refused (BST-3066: Helm release names would
collide).

The `deploy.sh` that `render` writes also pins the context (`KUBE_CONTEXT` overrides it).

## 4. Build and reference the Nexus image

Nexus publishes no container image (`catalog/products/nexus.yaml`). Build it from the commit the
catalog pins and push it to your registry:

```bash
docker login registry.example.com
ferrum-bastion build nexus --push registry.example.com/ferrum/ferrum-nexus --platform linux/amd64
```

`build nexus` options (`ferrum-bastion build nexus --help`): `--push <REPOSITORY>` pushes and
records the digest-pinned reference; `--tag <TAG>` sets the image name and tag (default
`ferrum-bastion/nexus:<version>-<short commit>`); `--platform <PLATFORM>` selects the target
platform, so match your nodes' architecture. Registry credentials come from the Docker credential
store, never from the command line.

Put the printed `repository@sha256:...` reference into `products.nexus.image.reference`,
replacing the example's all-zero placeholder digest, then re-lock. The reference becomes part of
`ferrum-stack.lock`, so it works from any checkout. (Without it, the CLI falls back to the push
record in the local `.bastion/builds/`.) The image is locked once for the whole stack: an
environment's `overrides` may not set `products.nexus.image` (BST-3026). A stack with no Nexus
image gets warning BST-3091 from `validate`, and render stops with BST-4011 (exit 6). Kubernetes
targets need a digest-pinned registry image; a local build is not enough.

## 5. Secrets on Kubernetes

The stack only holds references (ADR-0006). At deploy time the CLI resolves them and creates these
Secrets in the target namespace (names are fixed by the render contract, section 3.4):

| Secret | Keys |
|---|---|
| `ferrum-edge-credentials` | `admin-jwt-secret`, `cp-dp-grpc-jwt-secret`, `basic-auth-hmac-secret`, `metrics-bearer-token`, optional `admin-jwt-viewer-secret` (the two admin keys only where a control plane runs) |
| `ferrum-edge-dp-credentials` | `admin-jwt-secret` (`edgeDpAdminJwt`): the data planes' own admin key, cp-dp mode with Kubernetes data planes only |
| `ferrum-edge-db` | `url` |
| `ferrum-edge-admin-tls` | `tls.crt`, `tls.key`, `ca.crt` |
| `ferrum-edge-frontend-tls` | `tls.crt`, `tls.key` (with frontend TLS) |
| `ferrum-cp-grpc-tls`, `ferrum-cp-grpc-ca` | cp-dp mode only; data planes get the CA-only Secret |
| `ferrum-foundry-credentials` | `jwt-secret`, `trusted-proxy-secret` or `bff-auth-token` |
| `ferrum-foundry-oauth2-proxy` | `client-id`, `client-secret`, `cookie-secret` |
| `ferrum-nexus-credentials` | `secret-key`, `admin-jwt-secret`, optional `bootstrap-token` |
| `ferrum-nexus-db` | `url` |
| `ferrum-postgres-credentials` | `postgres-password` (evaluation database only) |

How they are written:

- **Values pass through stdin only.** Secret manifests go to `kubectl ... -f -`; values are never
  on a command line and never in `rendered/`, the lockfile, plans or history.
- **Generated-only Secrets** (every key from `generate`, and generated TLS) are created with
  `kubectl create -f -` only if they do not exist, and never overwritten. Every `generate` value is
  also kept in `.bastion/secrets/<stack>/<env>/generated.env` (directory 0700, file 0600) so later
  deploys reuse it. Generated TLS (the admin, frontend and cp-dp gRPC certificates) lives only in
  the cluster.
- **Other Secrets** (values from `env`, `file`, `aws`, `azure`, `gcp`, `vault` or `sops`
  references) are written with
  `kubectl apply --server-side --field-manager=ferrum-bastion --force-conflicts -f -`. Bastion never
  uses client-side `kubectl apply`, which would copy the values into the
  `last-applied-configuration` annotation.
- **`kubernetes:` references** adopt a Secret you already manage. Bastion never copies values into
  a referenced Secret (BST-3042, BST-3043).
- **`externalSecret` references** render `ExternalSecret` objects (`external-secrets.io/v1`) into
  `manifests/external-secrets.yaml`, targeting the same Secret names. External Secrets Operator
  then owns the whole Secret, so all secret references of one Secret must use it (BST-3043).

The generated admin certificate covers the admin Service names, `localhost` and `127.0.0.1`. A
generated frontend certificate covers only the in-cluster Service names, `localhost` and
`127.0.0.1`. For clients that connect by your public host names, use
`frontendTls: {mode: existing, kubernetesSecret: <your kubernetes.io/tls Secret>}`.
`validate` refuses `frontendTls.mode: cert-manager` on Kubernetes targets (BST-4104).

In `cp-dp` mode the Edge chart mounts the whole gRPC trust Secret into data-plane pods, so they
never mount the control plane's certificate Secret. `grpcTls.mode: generated` creates the CA-only
Secret `ferrum-cp-grpc-ca` for you. With `cert-manager`, or `existing` on a Kubernetes control
plane, create a Secret holding only `ca.crt` and name it in `grpcTls.caKubernetesSecret`
(BST-3077, BST-3078).

Foundry OIDC on Kubernetes needs `redirectUrl` (`https://<public host>/oauth2/callback`) and at
least one entry in `emailDomains` (`["*"]` accepts any user your identity provider
authenticates); validation refuses the stack otherwise (BST-3086). Every signed-in user gets
`role` (default `viewer`) on the Edge namespace (`products.edge.namespace`). To take the role and
the namespaces from the identity provider, set `roleClaim` and `namespacesClaim` (claims carrying
`viewer`/`operator`/`admin` and a comma-separated namespace list; ferrum-foundry@v1.0.0
`docs/authentication.md`). The oauth2-proxy cookie secret must be 16, 24 or 32 bytes:
`foundryOidcCookieSecret: {generate: {}}` produces 32 characters; a value you supply is checked at
deploy time (BST-6112), for example `openssl rand -base64 32 | tr -- '+/' '-_'`.

The example reads the OIDC client secret from the environment of the deploying process:

```bash
export FOUNDRY_OIDC_CLIENT_SECRET=...     # foundryOidcClientSecret: {env: FOUNDRY_OIDC_CLIENT_SECRET}
```

## 6. Validate, plan and deploy `staging`

```bash
ferrum-bastion validate
ferrum-bastion lock
ferrum-bastion plan --env staging
ferrum-bastion deploy --env staging
ferrum-bastion verify --env staging
ferrum-bastion status --env staging
```

The plan for `staging` has these steps, in order:

0. `preflight`: read-only. Before anything changes, the namespace, every Helm release, every
   Secret Bastion manages, (in file mode) the resources ConfigMap and the ExternalSecrets and
   Certificates of `manifests/` are checked for Bastion's ownership labels; the first object that
   exists without them stops the run (BST-5301 to BST-5305, below). So does a Secret an
   ExternalSecret or Certificate would write that its controller did not write for Bastion's
   object (BST-5306);
1. `namespace`: server-side apply of `manifests/namespace.yaml` (skipped with
   `createNamespace: false`). A namespace that already exists without Bastion's ownership labels
   for this stack and environment is refused (BST-5301); set `createNamespace: false` to deploy
   into a namespace you manage, and Bastion then never modifies or deletes it;
2. `lease`: a `coordination.k8s.io` Lease named after the stack and environment, the
   cluster-side deployment lock (`plan` prints its exact name). It is renewed before every later
   step, and the run stops (BST-5002) if another run has taken it;
3. `secrets`: the Secrets above. An existing Secret of the same name that Bastion did not create
   is never overwritten or adopted (BST-5303);
4. `helm upgrade --install --wait --timeout` for `ferrum-postgres`, `ferrum-edge`,
   `ferrum-foundry`, `ferrum-nexus` in that order. A release of the same name that Bastion did not
   install is refused (BST-5302);
5. `verify`: health requests inside the pods (`ferrum-edge health` in an Edge pod, Foundry
   `/api/health/ready`, Nexus `/api/health`), and `helm status` of the `ferrum-postgres` release.

`render` warns BST-4107: the Edge NetworkPolicy admits the admin port only from Foundry and
Nexus pods. Data-plane pods reach the control plane's CP/DP gRPC port (50051) only, through
Bastion's `ferrum-cp-grpc-from-dp` NetworkPolicy (`manifests/network-policies.yaml`), and hold
none of the control plane's admin credentials: their admin JWT key is `edgeDpAdminJwt` (generated
by the `distributed` and `hybrid` profiles) and their admin API listens on loopback only. If
Prometheus scrapes the control plane, add a NetworkPolicy of your own that admits your Prometheus
pods to the admin port. `networkPolicy.allowedNamespaceSelectors` is combined with the pod
selectors (AND), so setting it would cut off Foundry and Nexus.

### Evaluation without an identity provider

The CLI kind test deploys the same profile with Foundry static auth instead of trusted-proxy. These
are the stack settings it uses (`tests/e2e/cli/kind.sh`):

```yaml
spec:
  products:
    foundry:
      authMode: static        # evaluation only; trusted-proxy needs an identity provider
      replicas: 1             # static auth is single-replica (BST-3099)
  secrets:
    foundryBffToken: {generate: {}}   # static auth (evaluation)
```

Without `replicas: 1`, validation fails with BST-3099 (the api-management profile defaults to 2
replicas, and static sessions live in process memory). Without `foundryBffToken`, it fails with
BST-3040. Remove the `foundry.oidc` block as well: OIDC settings require
`authMode: trusted-proxy` (BST-3092). Use this variant only in a stack without protected
environments (for example, drop `production` from your copy): `validate` checks every
environment, and a protected one refuses static auth (BST-3011, exit 5).

## 7. Reaching the services

| Service | Address | Notes |
|---|---|---|
| Edge proxy | Service `ferrum-edge-ferrum-gateway`, port 80 (443 with frontend TLS) | type from `kubernetes.serviceType` |
| Edge admin API | `https://ferrum-edge-ferrum-gateway-admin.<namespace>.svc:9443` | TLS only, private CA in `ferrum-edge-admin-tls`; NetworkPolicy admits Foundry and Nexus (data planes reach the control plane's gRPC port only) |
| Foundry | Service `ferrum-foundry`, port 80 | ClusterIP |
| Nexus | Service `ferrum-nexus`, port 80 | ClusterIP |

The CLI renders no Ingress or HTTPRoute. The Foundry and Nexus NetworkPolicies admit only pods
labelled `bastion.ferrumedge.com/ferrum-foundry-client: "true"` or
`bastion.ferrumedge.com/ferrum-nexus-client: "true"` in the same namespace. To admit your ingress
controller, label it or add your own NetworkPolicy. `kubectl port-forward` is not subject to
NetworkPolicy.

A manual health check inside an Edge pod needs
`/app/ferrum-edge health --tls --tls-no-verify --host 127.0.0.1`: the Edge CLI verifies only
against public roots and has no CA option, so a plain `ferrum-edge health` fails with a private-CA
admin certificate (`kubernetes/README.md`, findings 1 and 2).

## 8. HTTP/3 on port 443

Set both in the stack:

```yaml
spec:
  products:
    edge:
      http3: true
      frontendTls: {mode: generated}    # or {mode: existing, kubernetesSecret: <name>}
```

`http3` without frontend TLS fails validation (BST-3013). With it, the CLI renders the settings of
the `gateway-http3` values profile into `values/ferrum-edge.yaml`:

- `ports.proxyHttps: 443` and `service.httpsPort: 443`, so the Service publishes TCP and UDP 443
  and Edge listens on 443. Edge advertises `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`; with the
  defaults of the Edge 1.0.1 chart (Service 443, container 8443) clients would be sent to UDP 8443,
  where nothing listens.
- `podSecurityContext.sysctls: net.ipv4.ip_unprivileged_port_start=443`, so the non-root container
  (UID 65532, all capabilities dropped) can bind 443;
- `env.FERRUM_ENABLE_HTTP3: "true"` and `tls.frontend` from `ferrum-edge-frontend-tls`.

Recorded on kind: the non-root pod bound 443, the Service published `TCP/443` and `UDP/443`, a
certificate-verified HTTPS request returned `Alt-Svc: h3=":443"; ma=86400`, and a QUIC datagram to
the Service UDP port got a Version Negotiation reply listing QUIC v1. A complete HTTP/3 request has
not been recorded.

Outside kind:

- TCP and UDP must share the client-facing address. A `LoadBalancer` Service with both protocols on
  one port needs `MixedProtocolLBService` (GA in Kubernetes 1.26) and a cloud load balancer that
  supports it. Not tested by Bastion.
- L7 load balancers and Ingress controllers cannot carry QUIC. Use an L4 (network) load balancer.
- Provider notes: [AWS](../providers/aws.md), [Azure](../providers/azure.md),
  [GCP](../providers/gcp.md).

## 9. Protected environments

The example's `production` environment:

```yaml
- name: production
  protected: true
  promotesFrom: staging
  maintenanceWindow: {days: [tue, thu], start: "06:00", durationMinutes: 120, timezone: UTC}
```

```bash
ferrum-bastion plan --env production
ferrum-bastion deploy --env production --confirm production
```

| Rule | Refusal |
|---|---|
| Deploying needs `--confirm <env>`, or the environment name typed at an interactive prompt | BST-5101, exit 5 |
| `maintenanceWindow` (UTC only; `days`, `start`, `durationMinutes` 15-1440). Outside it the deploy is refused unless `--ignore-maintenance-window` is given | BST-5102, exit 5 |
| `promotesFrom: staging`: on every target of `staging`, the latest run that changed it, recorded in the same state directory, must be a `deploy` or `apply` that used the same lock digest and records that the target's own deployment and verify steps succeeded (a later `provision`, `destroy` or failed deployment takes the evidence away); a `--target` run covers only its targets | BST-5103, exit 5 |
| `--update-lock` is refused; change the lock with `ferrum-bastion lock` and review it like code | BST-4003, exit 5 |
| Foundry static auth | BST-3011 |
| The in-cluster evaluation PostgreSQL | BST-3032 |
| Foundry or Nexus without Edge admin TLS | BST-3030 |
| Plaintext CP/DP gRPC | BST-3033 |
| `generate` secrets on compose or VM targets | BST-3031 |
| A profile or target type whose catalog status is `experimental` is refused unless `--allow-experimental` is given | BST-5106, exit 5 |
| `destroy` needs `--allow-protected` in addition to its confirmation (`--confirm <env>` or the typed name) | BST-5201, BST-5202 |

Promotion is checked against the local deployment history, so deploy `staging` and `production`
from the same state directory (`.bastion/` next to the stack file, or `--state-dir`), or persist
it between CI jobs. The CI templates and the approved-plan comparison are described in
[`pipelines/README.md`](../../pipelines/README.md).

## 10. Drift, diff and redeploys

- `ferrum-bastion drift --env staging` compares live Helm values with the last successful deployment;
  `--fail-on-drift` exits 1 when something drifted. A redeploy repairs drift.
- A redeploy also restores fields someone changed by hand on the rendered objects, for example a
  replica count set with `kubectl scale`, with Helm 3.14+ and Helm 4 alike. Helm 4 installs
  releases with server-side apply, which refuses to overwrite a field another field manager
  (here `kubectl`) owns; before each upgrade Bastion (and the rendered `deploy.sh`) reads
  `helm get metadata` and passes `--force-conflicts` when it reports `applyMethod: ssa`. Helm 3
  and releases applied client-side restore those fields through Helm's three-way merge and get no
  flag. Bastion renders a fixed replica count, so do not attach your own HorizontalPodAutoscaler to
  a Bastion-managed Deployment: every redeploy resets it to the configured count, with either
  Helm version.
- `ferrum-bastion diff --env staging` shows a unified diff between a fresh render and the last
  deployed render.
- A second `deploy` with no change restarts no pod. Helm still records a new revision for each
  release.

## 11. Hand-off to GitOps (Argo CD, Flux)

If you want Argo CD or Flux to own the application releases, render the environment into your
deployment repository and commit the output:

```bash
ferrum-bastion render --env production --out /path/to/deploy-repo/rendered
```

This writes `rendered/<stack>/<env>/<target>/`: the vendored and bridge charts under `helm/`,
`values/<release>.yaml`, `manifests/`, `deploy.sh`, a `README.md` and `bastion.render.json`. It
contains no secret values. `render` refuses to overwrite a directory Bastion did not write
(BST-4101).

Examples:

- [`gitops/argocd`](../../gitops/argocd/): an `AppProject`, an `Application` for `ferrum-edge`,
  and `ApplicationSet`s for the three application releases (`ferrum-edge`, `ferrum-foundry`,
  `ferrum-nexus`) and for the plain manifests, plus a staging `Application`
  (`ferrum-postgres-staging`) for staging's managed PostgreSQL release (`helm/charts/bastion-postgres`
  with `values/ferrum-postgres.yaml`; `prod` uses referenced external PostgreSQL). **Production is
  synced manually**: the production Application has no `automated` block, and both ApplicationSets
  enable automated sync only for environments that explicitly set `autoSync: true` (`prod` sets
  `autoSync: false`, and newly added destinations stay manual by default). The manifests
  ApplicationSet and `ferrum-postgres-staging` never prune, and both ApplicationSets set
  `spec.syncPolicy.preserveResourcesOnDeletion: true` so removing an environment or deleting an
  ApplicationSet never cascade-deletes a live namespace, PVCs, or Secrets. To tear down
  Argo-managed workloads deliberately, detach or delete the ApplicationSet first (leaving resources
  intact), then remove the Argo-managed Kubernetes resources explicitly and handle persistent PVCs
  and Secrets as a separate step (`ferrum-bastion destroy` applies only to deployments installed and
  tracked directly by the CLI; Argo CD renders Helm via `helm template` and creates no Helm release
  records).
- [`gitops/flux`](../../gitops/flux/): a `GitRepository` whose production ref is a release branch
  (`release/prod`), so moving that ref is the rollout; `HelmRelease`s for `ferrum-edge`,
  `ferrum-foundry` and `ferrum-nexus` (assuming referenced external databases for production; for an
  environment using managed PostgreSQL, add a `HelmRelease` for `ferrum-postgres` pointing at
  `helm/charts/bastion-postgres` and `values/ferrum-postgres.yaml` before Edge and Nexus, without
  destructive remediation) where Foundry and Nexus depend on Edge, and Edge and Nexus have no upgrade
  remediation, because an older version refuses a migrated database; a `Kustomization` for the manifests with `prune: false`.

Before you use them:

- The examples assume the path `rendered/acme/prod/kubernetes/`. The CLI names the last directory
  after the target (for the example stack, `rendered/shop/production/eu-west/`). Adjust `path`,
  `chart` and `valuesFiles`.
- Never point two tools at one release. Once Argo CD or Flux owns a release, stop running
  `ferrum-bastion deploy`, `deploy.sh` or `helm` against it.
- Give every environment its own destination: copy each environment's Kubernetes target from the
  stack (its cluster, as registered in Argo CD, and its `kubernetes.namespace`). Release names are
  fixed, so two environments in one cluster and namespace would manage the same objects, and
  staging's automated sync would overwrite production. The Argo CD examples use
  `https://staging.k8s.example.com` and `https://prod.k8s.example.com` with namespace `ferrum`; the
  `AppProject` admits exactly those two destinations. `tests/e2e/kubernetes/static.sh` refuses a
  shared destination.
- Secrets stay out of Git and must exist before the first sync. Use `externalSecret` references
  (their `ExternalSecret` objects are in `manifests/`), SOPS with Flux, or your own process. The CLI
  creates Secrets only as part of `deploy`, which also installs the releases. With
  `admin.tls.mode: generated` nothing but `deploy` creates `ferrum-edge-admin-tls`; in a
  GitOps-only flow use `admin.tls.mode: existing` with `kubernetesSecret`, or `cert-manager` with an
  `issuerRef` (rendered as a cert-manager Certificate; not exercised in recorded runs).
- **Pin `NEXUS_SECRET_KEY` to an immutable Secret before syncing Nexus through GitOps.** Argo CD and
  Flux apply the rendered Helm values directly and do not run the pre-Helm pinning step that
  `ferrum-bastion deploy` and `deploy.sh` perform. Because the rendered
  `ExternalSecret/ferrum-nexus-credentials` refreshes hourly so `admin-jwt-secret`,
  `bootstrap-token` and `smtp-password` rotate, letting Nexus fall back to `existingSecret` would
  allow an accidental remote change to overwrite `NEXUS_SECRET_KEY` and break decryption on the next
  pod restart. Before the first GitOps sync (or before handing off an existing Nexus installation):
  1. Verify your existing 32+ UTF-8 character Nexus master key's SHA-256 fingerprint (for an existing
     installation, confirm it matches the live Nexus Secret / `ferrum-nexus-key-marker` or
     `ferrum-bastion-target`'s `nexusEsoFingerprint`) and create a separately provisioned
     `immutable: true` Kubernetes `Secret` (for example `ferrum-nexus-key-<first-12-hex-of-sha256>`)
     containing only `secret-key`, never managed by an `ExternalSecret`.
  2. Set `secretKeySecret` to that immutable Secret's name in your GitOps values override
     (`nexusSecretKeySecret` in `gitops/argocd/applicationset-ferrum-suite.yaml` or
     `spec.values.secretKeySecret` in `gitops/flux/helmreleases.yaml`). ESO continues refreshing the
     other keys in `ferrum-nexus-credentials` while Nexus always reads `NEXUS_SECRET_KEY` from the
     immutable pin.
- **Argo CD SQLite PVC retention**: the `ferrum-nexus` chart annotates its SQLite
  `PersistentVolumeClaim` with `helm.sh/resource-policy: keep`,
  `argocd.argoproj.io/sync-options: Prune=false` and
  `argocd.argoproj.io/compare-options: IgnoreExtraneous`. `Prune=false` stops automated Argo CD sync
  pruning from deleting the claim if Nexus switches from SQLite to PostgreSQL; `IgnoreExtraneous`
  keeps the retained claim (no longer in the rendered manifests) from holding the Application
  `OutOfSync`, so `argocd app wait --sync --health` and other deployment gates complete after the
  switch. Argo CD still lists the claim as skipped for pruning. If an existing Argo CD-managed
  cluster created the SQLite PVC before this chart revision, sync the updated chart first (so the
  live PVC receives both annotations) before switching storage backends.
- Gateway resources (proxies, consumers, upstreams, plugin configs) belong to GitForgeOps or to
  you, never to Argo CD, Flux or Bastion (ADR-0005).
- No Argo CD or Flux sync has been exercised by a test in this repository.

## 12. Tear down

```bash
ferrum-bastion destroy --env staging --confirm staging
ferrum-bastion destroy --env staging --confirm staging --delete-data
```

Without `--delete-data`, `destroy` uninstalls the Helm releases in reverse order and deletes
Bastion's ExternalSecrets and Certificates with the Secrets their controllers wrote for them, the
Bastion-managed Secrets (including generated TLS), the file-mode ConfigMap and the Lease. It keeps
the data and what is needed to use it again: the PersistentVolumeClaims; the generated PostgreSQL
superuser password in `ferrum-postgres-credentials` (or, when that Secret is missing or has no
`postgres-password`, the managed-database URL Secrets `ferrum-edge-db` / `ferrum-nexus-db` that
carry it); and the Nexus secret key, in `ferrum-nexus-credentials` or, when an ExternalSecret
supplied it, in the immutable `ferrum-nexus-key-<first-12-hex-of-sha256>` copy, with the
`ferrum-nexus-key-marker` ConfigMap. Each kept Secret is reported as `skipped` (the reason is in
the `detail` field of `-o json`). `--delete-data` also deletes the PVCs of `ferrum-postgres` and
`ferrum-nexus` and those Secrets. When a PVC deletion fails or one of those PVCs survives (for
example one restored without Bastion's ownership labels), it keeps the Secrets that data needs (the
PostgreSQL password for a surviving `ferrum-postgres` PVC; the Nexus key and marker when the
surviving PVC holds Nexus data); it also keeps a generated Nexus key and its marker when Nexus used
a referenced external database. It deletes the namespace only if Bastion created it
(`kubernetes.createNamespace`): a namespace that still holds objects without this stack
environment's ownership labels, or objects `destroy` kept, stays and is reported. Deleting the
namespace deletes whatever else carries those labels. Referenced Secrets and databases are never
touched. Protected environments also need `--allow-protected`.

## See also

- [Troubleshooting](troubleshooting.md)
- [Kubernetes bundle reference](../../kubernetes/README.md) (hand install, values profiles, chart findings)
- [Render contract](../architecture/render-contract.md), section 3
- [CLI reference](../../cli/README.md)
