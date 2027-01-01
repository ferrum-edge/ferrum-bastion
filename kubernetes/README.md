# Kubernetes bundle

Bastion's Kubernetes target: Helm charts, values profiles, plain manifests, a kustomize variant and
GitOps examples. For each Kubernetes target, `ferrum-bastion render` writes
`rendered/<stack>/<environment>/<target>/`: the charts the target's releases use, copied unchanged to
`helm/charts/` and `helm/vendor/`, and generated `values/<release>.yaml`, `manifests/*.yaml`,
`deploy.sh` and `uninstall.sh` (render contract section 3). The values profiles, the sample manifests
and `kustomize/` below are not copied. Everything here also works **without Bastion**: see
[Hand install](#hand-install-without-bastion).

| Path | Content |
|---|---|
| `helm/vendor/ferrum-gateway`, `helm/vendor/ferrum-mesh` | upstream ferrum-edge charts, byte-for-byte (ADR-0007) |
| `helm/charts/ferrum-foundry` | bridge chart for Ferrum Foundry ([README](helm/charts/ferrum-foundry/README.md)) |
| `helm/charts/ferrum-nexus` | bridge chart for Ferrum Nexus ([README](helm/charts/ferrum-nexus/README.md)) |
| `helm/charts/bastion-postgres` | evaluation-only PostgreSQL ([README](helm/charts/bastion-postgres/README.md)) |
| `helm/values-profiles/<profile>/<release>.yaml` | hand-usable values per deployment profile |
| `manifests/` | Namespace (PSA restricted), NetworkPolicies, quota/limits, RBAC, ExternalSecrets, Gateway API |
| `kustomize/` | `helm template` base of the gateway chart + dev/prod overlays |
| `../gitops/argocd`, `../gitops/flux` | Argo CD and Flux examples |
| `../tests/e2e/kubernetes/` | `static.sh` (lint/render/kubeconform) and `run.sh` (real kind e2e) |

## Chart sources and vendoring policy

Ferrum Edge does not publish its charts to any Helm or OCI repository, so Bastion vendors them from
the release tag pinned in `catalog/products/edge.yaml` (ferrum-edge `v1.7.0`, commit
`4b510626b22ca87b3625f7d3db5a550a617899a8`).

- `scripts/vendor-upstream-charts.sh --source <ferrum-edge checkout> [--tag <tag>]` refuses a
  checkout whose HEAD or tag differs from the catalog commit or that has local changes, copies the
  tracked files of `charts/ferrum-gateway` and `charts/ferrum-mesh`, proves every file equals the git
  blob at that commit, and writes `UPSTREAM.md` (repository, tag, commit, date, per-file sha256).
- `scripts/verify-vendored-charts.sh [--source <checkout>]` re-hashes every file against
  `UPSTREAM.md` (changed, missing or extra files fail) and optionally re-checks the blobs upstream.
  It runs in `make catalog`, `static.sh` and `run.sh`.
- `scripts/verify-catalog.py` (also in `make catalog`) ties each Edge version's
  `charts[].vendoredPath` to the catalog. The directory's `UPSTREAM.md` must name a catalog
  version of Edge, with its commit, that recorded the same path, and its `Chart.yaml` must carry the
  catalog's chart version and appVersion. With `--online` it also compares the directory's git tree
  with the upstream tree at each version's tag.
- Vendored files are never edited. Customization happens only through values. Foundry and Nexus
  have no upstream chart; their bridge charts are Bastion-owned and map only documented settings.

## Releases, Secrets and in-cluster endpoints

| Order | Release | Chart | Secrets it reads (render contract 3.4) |
|---|---|---|---|
| 0 | `ferrum-postgres` (evaluation only) | `helm/charts/bastion-postgres` | `ferrum-postgres-credentials` |
| 1 | `ferrum-edge` (or `ferrum-cp` + `ferrum-dp`) | `helm/vendor/ferrum-gateway` | `ferrum-edge-credentials`, `ferrum-edge-db`, `ferrum-edge-admin-tls`; `ferrum-dp` reads `ferrum-edge-dp-credentials` for its admin key and no database or admin TLS Secret |
| 2 | `ferrum-foundry` | `helm/charts/ferrum-foundry` | `ferrum-foundry-credentials`, `ferrum-foundry-oauth2-proxy`, CA from `ferrum-edge-admin-tls` |
| 3 | `ferrum-nexus` | `helm/charts/ferrum-nexus` | `ferrum-nexus-credentials`, `ferrum-nexus-db`, CA from `ferrum-edge-admin-tls` |

- Edge admin API (TLS only): `https://ferrum-edge-ferrum-gateway-admin.<namespace>.svc:9443`
  (Service `<release>-ferrum-gateway-admin`, port name `admin-https`; rendered only with
  `admin.service.enabled: true`). For `cp-dp` the admin API is the CP's:
  `ferrum-cp-ferrum-gateway-admin`.
- Edge proxy: Service `ferrum-edge-ferrum-gateway`, port 80 -> 8000 (443 -> 8443 only with frontend TLS).
  With HTTP/3 the Service must not remap the HTTPS port: see [HTTP/3 (QUIC)](#http3-quic-port-rule).
- Foundry `ferrum-foundry:80`, Nexus `ferrum-nexus:80`, PostgreSQL `ferrum-postgres:5432`.
- The admin certificate's SANs must cover the admin Service names (`<svc>`, `<svc>.<ns>`,
  `<svc>.<ns>.svc`, `<svc>.<ns>.svc.cluster.local`), `localhost` and `127.0.0.1`; Foundry and Nexus
  verify it against `ca.crt` from the same Secret. `admin-jwt-secret` (Edge), `jwt-secret`
  (Foundry) and `admin-jwt-secret` (Nexus) must hold the same value.
- Create Secrets with `kubectl create` or server-side apply, never client-side `kubectl apply`
  (it copies the values into the `last-applied-configuration` annotation).
- `cp-dp` additionally needs the gRPC TLS Secret `ferrum-cp-grpc-tls` (profile `distributed`) for the
  control plane, and for the data planes `ferrum-cp-grpc-ca` holding only its `ca.crt` (the chart
  mounts the whole `tls.dpGrpc` Secret, so pointing data planes at `ferrum-cp-grpc-tls` would give
  them the control plane's gRPC private key) and `ferrum-edge-dp-credentials` holding an
  `admin-jwt-secret` of their own (never the control plane's value), and
  `gateway-http3` the proxy TLS Secret `ferrum-edge-frontend-tls` (`kubernetes.io/tls`, SANs for
  your public host names).

## HTTP/3 (QUIC) port rule

**Bastion keeps the UDP port clients reach equal to `FERRUM_PROXY_HTTPS_PORT`.** Once its QUIC
listener is live, Edge adds `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"; ma=86400` to HTTP/1.1 and
HTTP/2 responses (ferrum-edge v1.0.1 `docs/http3.md:44-49`, `src/proxy/mod.rs:11262-11266`). The
vendored chart sets `FERRUM_PROXY_HTTPS_PORT` from `ports.proxyHttps` (default 8443). It publishes
the Service TCP `https` and UDP `https-quic` ports on `service.httpsPort` (default 443).

- **Edge 1.0.1** has no setting to advertise another port. With the chart defaults, a client that
  connects to 443 is told to switch to UDP 8443 on the load balancer, where nothing listens. The
  QUIC attempt fails, clients stay on TCP, and HTTP/3 is never used, without any error on the
  server.
- **Edge 1.4.0** has `FERRUM_HTTP3_ADVERTISED_PORT`, and its chart sets it to `service.httpsPort`
  (ferrum-edge v1.4.0 `docs/http3.md:52-60`), so its defaults advertise the published port.

With the chart of Edge 1.0.1, **`service.httpsPort` must equal `ports.proxyHttps`**. Bastion renders
both the same for every suite, which is correct with either chart. Profile
`helm/values-profiles/gateway-http3/` does this on 443 (verified on kind, see Tests):

- `ports.proxyHttps: 443` and `service.httpsPort: 443` (TCP and UDP);
- `podSecurityContext.sysctls: [{name: net.ipv4.ip_unprivileged_port_start, value: "443"}]` lets the
  non-root container (UID 65532, all capabilities dropped) bind 443 in its own network namespace.
  It is a namespaced "safe" sysctl, which the kubelet allows by default and Pod Security
  `baseline`/`restricted` permit (Kubernetes >= 1.22). The chart's other `podSecurityContext`
  defaults stay because Helm merges maps;
- `tls.frontend` from Secret `ferrum-edge-frontend-tls`. Without frontend TLS, Edge starts no HTTPS
  or QUIC listener and the chart publishes neither port. QUIC always uses TLS 1.3;
- `env.FERRUM_ENABLE_HTTP3: "true"`.

The alternative is 8443 everywhere (`service.httpsPort: 8443`). It needs no sysctl, but client URLs
must then carry `:8443`.

Infrastructure requirements:

- `Alt-Svc` names only a port, so TCP and UDP must share the client-facing address. A
  `LoadBalancer` Service with both protocols on one port needs `MixedProtocolLBService` (GA in
  Kubernetes 1.26) and a cloud load balancer that supports it.
- L7 load balancers and Ingress controllers terminate TCP and cannot carry QUIC. Expose Edge
  through an L4 (network) load balancer.
- With `FERRUM_FRONTEND_PROXY_PROTOCOL_HTTPS`, QUIC clients are identified by their UDP source
  address. That is the load balancer's address unless the load balancer preserves client IPs for
  UDP (ferrum-edge v1.0.1 `docs/client_ip_resolution.md:204`).

`static.sh` fails any render whose Service UDP port differs from the Service TCP HTTPS port, the
container port or `FERRUM_PROXY_HTTPS_PORT`. Its negative checks show that the rule catches the
chart defaults and both one-sided overrides.

## Findings about the upstream ferrum-gateway chart

Verified by reading the chart at v1.0.1 and, where marked, on the kind e2e with it. Read again at
v1.4.0: they still hold, except where an item says otherwise.

1. **Admin-TLS probes need no override (verified on kind).** With `ports.adminHttp: 0` and
   `tls.admin`, the chart computes exec probes `/app/ferrum-edge health [--live] --tls
   --tls-no-verify --host 127.0.0.1` (`templates/deployment.yaml:13-15`); both replicas became Ready
   and stayed at 0 restarts.
2. **Manual health checks need `--tls --tls-no-verify --host 127.0.0.1`.** Inside an Edge pod,
   plain `ferrum-edge health` and `ferrum-edge health --tls` both exit 1 with "Failed to send TLS
   request; check endpoint and certificate trust" when the admin certificate comes from a private CA:
   the CLI verifies only against public web roots and has no CA option (`src/cli.rs:1744-1793`).
3. **Digest pinning only through the tag:** `image.tag: "v1.0.1@sha256:<digest>"`; the strict schema
   rejects `image.digest` (also checked by `static.sh`). Up to Edge 1.5.0 the mesh chart appends `-ebpf`
   after a digest for its node-agent/ambient tiers, which breaks digest references. The 1.6.0 chart takes
   `<tag>-ebpf@sha256:<digest>` and refuses a digest whose tag names another variant.
4. **No Ingress or Gateway API templates** in `ferrum-gateway`, and no RBAC, except that the v1.4.0
   chart can grant data planes `get` on named Gateway listener Secrets
   (`gatewayApi.secretReaderRbac`, off by default; Bastion does not set it). Gateway API control lives in
   the ferrum-mesh control plane (GatewayClass `ferrum`, controller `ferrum.io/gateway-controller`)
   and needs the **experimental** Gateway API v1.5.1 CRDs; see `manifests/gateway-api/`.
5. **Strict values schema** (`additionalProperties: false`) and a reserved environment list: names
   the chart manages (e.g. `FERRUM_ADMIN_JWT_SECRET`, `FERRUM_METRICS_BEARER_TOKEN`) are refused in
   `env`/`extraEnv`. `FERRUM_BASIC_AUTH_HMAC_SECRET` is not reserved and is delivered through
   `extraEnv` + `secretKeyRef`.
6. **NetworkPolicy is fail-closed for admin/gRPC ports:** with empty selectors the admin port gets
   no allow rule (nothing reaches it); proxy ports are open. Namespace and pod selectors pair as a
   cartesian product. Verified on kind: Foundry and Nexus (listed) reach 9443, an unlisted pod times
   out, the proxy port stays open.
7. **Kubernetes >= 1.29** is required (the preStop hook uses the `sleep` action).
8. Edge propagates admin-API changes to other replicas on the next database poll
   (`FERRUM_DB_POLL_INTERVAL`, default 30 s). The e2e sets 5 s and saw both replicas serve a new proxy
   within seconds.
9. Edge never uses Kubernetes Leases; `k8s://` secret sources need the Role in
   `manifests/rbac/edge-k8s-secret-sources.yaml` (get/list/watch on the Secrets the sources name).
10. **HTTP/3 with the default ports advertises an unreachable port** in v1.0.1. `ports.proxyHttps`
    (8443) and `service.httpsPort` (443) differ by default, but Edge advertises
    `FERRUM_PROXY_HTTPS_PORT` in `Alt-Svc`. The v1.0.1 chart neither derives one value from the other
    nor refuses the combination; the v1.4.0 chart sets `FERRUM_HTTP3_ADVERTISED_PORT`. See
    [HTTP/3 (QUIC) port rule](#http3-quic-port-rule).

Cross-product finding: Edge `FERRUM_BACKEND_ALLOW_IPS` and Nexus `allowPrivateUpstreams` must agree.
With Edge allowing private backends (`both`) and Nexus left at its default, Nexus reports the
gateway `degraded` (backend egress not verified) and refuses to publish APIs. The profiles keep
Edge at `public` and Nexus at `false`; the kind e2e relaxes both together because its test backend
is in-cluster.

## Values profiles

`helm/values-profiles/<profile>/<release>.yaml` mirror `profiles/` (`gateway-http3` is a variant of
`gateway`) and use namespace `ferrum` and
the `bastion.ferrumedge.com/{stack,environment,ownership}` labels. Replace example hosts, IdP and
registry values before use.

| Profile | Releases | Notes |
|---|---|---|
| `local` | edge (file mode, 1 replica), foundry (static auth, `allowInsecureStatic`), nexus (sqlite) | laptop/kind only |
| `gateway` | edge (file mode, 2 replicas, admin on loopback, LoadBalancer) | gateway only |
| `gateway-http3` | `gateway` plus HTTP/3: frontend TLS, container and Service TCP+UDP 443 (unprivileged-port sysctl) | kind e2e evidence (1 replica, ClusterIP; see Tests) |
| `api-management` | postgres, edge (database, admin TLS, 2 replicas), foundry (oauth2-proxy sidecar, Ingress), nexus (postgres, Ingress) | kind e2e evidence (oauth2-proxy and Ingress disabled there; see Tests) |
| `enterprise` | edge (3 replicas, PDB 2, zone spread, ServiceMonitor), foundry (oauth2-proxy Deployment, HTTPRoute), nexus (managed DB, SMTP, HTTPRoute) | render + kubeconform only |
| `distributed` | ferrum-cp, ferrum-dp (gRPC TLS + JWT; own admin key in `ferrum-edge-dp-credentials`, gRPC-only access to the CP via `manifests/networkpolicy-distributed-cp-grpc.yaml`), foundry against the CP admin API | render + kubeconform only |
| `ai-gateway` | postgres, edge (`FERRUM_PLUGIN_SECRET_OPENAI_API_KEY` from an optional Secret), foundry | render + kubeconform only |

Nexus profiles leave `image.digest: ""`: Nexus publishes no image, so you must build or supply one
and set its digest; rendering fails otherwise. The [hand install](#hand-install-without-bastion) has
the complete build command.
Foundry and Nexus NetworkPolicies admit nothing until you list your ingress controller or Gateway
namespace in `networkPolicy.allowedNamespaceSelectors`.

## Hand install (without Bastion)

This installs the `api-management` profile with `helm` and `kubectl` only, from the root of the
extracted bundles archive (or a checkout). For a first look without an identity provider, a load
balancer or a registry, use the CLI with
[`examples/kubernetes-evaluation`](../examples/kubernetes-evaluation/ferrum-stack.yaml) instead.

Before you start:

- Edit the files in `kubernetes/helm/values-profiles/api-management/`: `issuerUrl`, `redirectUrl`, `emailDomains`,
  `allowedGroups` and the host names in `ferrum-foundry.yaml`, the host names in `ferrum-nexus.yaml`,
  and your ingress controller in both files' `ingress` and `networkPolicy`. oauth2-proxy contacts the
  issuer when it starts, so Foundry never becomes ready with the example's `idp.example.com`.
- Register `redirectUrl` with your OIDC provider, and save the client secret to a file only you can
  read.
- Foundry and Nexus are published over HTTPS. You need a certificate and its key for each host name, as
  PEM files. The block makes the Secrets `foundry-tls` and `portal-tls` from them, which the Ingresses
  name. If cert-manager issues them instead, replace the two `create secret tls` lines with your
  Certificates and `kubectl -n "$NS" wait --for=condition=Ready certificate --all`.
- The gateway's Service is a `LoadBalancer`, and `helm --wait` waits for its address. On a cluster that
  provisions none, set `service.type: ClusterIP` in `ferrum-edge.yaml`.
- You need `docker` with buildx, logged in to a registry that your nodes can pull from.

The first block holds your settings. `CTX` is a name from `kubectl config get-contexts -o name`; the
values files name the namespace `ferrum`; every file is an absolute path; `NODE_PLATFORM` is that of
your nodes:

```bash
CTX=my-cluster
NS=ferrum
NEXUS_IMAGE=registry.example.com/ferrum/ferrum-nexus
NODE_PLATFORM=linux/amd64
OIDC_CLIENT_ID=ferrum-foundry
OIDC_CLIENT_SECRET_FILE="$HOME/foundry-oidc-client-secret"
FOUNDRY_CERT="$HOME/foundry.crt"
FOUNDRY_KEY="$HOME/foundry.key"
PORTAL_CERT="$HOME/portal.crt"
PORTAL_KEY="$HOME/portal.key"
```

The second block installs everything. It stops at the first command that fails, and every command names
the cluster, so the kubeconfig's current context is never used. In order, it checks the OIDC client
secret; builds the pinned Nexus commit and pushes it; creates the Secrets from files in `secrets/`, so
that no value is on a command line; makes a CA and the admin certificate (any CA will do, the names in
it are what matters); checks that the Ingress certificates are there; and installs the charts:

```bash
(
  set -euo pipefail
  kubectl() { command kubectl --context "$CTX" "$@"; }
  helm() { command helm --kube-context "$CTX" "$@"; }

  umask 077
  mkdir -p secrets
  tr -d '\r\n' <"$OIDC_CLIENT_SECRET_FILE" >secrets/oidc-client-secret
  grep -q '[^[:space:]]' secrets/oidc-client-secret || { echo "$OIDC_CLIENT_SECRET_FILE is empty" >&2; exit 1; }

  NEXUS_REF="$(scripts/build-nexus-image.sh --commit 820015a56cb84e0df1e2036239d75e15d6e0d1bf \
    --tag ferrum-bastion/nexus:1.7.0-820015a --push "$NEXUS_IMAGE" --platform "$NODE_PLATFORM" |
    sed -n 's/.*"reference":"\([^"]*\)".*/\1/p')"
  echo "${NEXUS_REF:?the Nexus build printed no reference}"

  kubectl apply -f kubernetes/manifests/namespace.yaml -f kubernetes/manifests/networkpolicy-baseline.yaml

  cd secrets
  for f in admin-jwt-secret cp-dp-grpc-jwt-secret basic-auth-hmac-secret metrics-bearer-token \
           trusted-proxy-secret nexus-secret-key nexus-bootstrap-token pg-password; do
    openssl rand -hex 32 | tr -d '\n' >"$f"
  done
  printf 'postgres://postgres:%s@ferrum-postgres.%s.svc:5432/ferrum' "$(cat pg-password)" "$NS" >edge-db-url
  printf 'postgres://postgres:%s@ferrum-postgres.%s.svc:5432/nexus' "$(cat pg-password)" "$NS" >nexus-db-url
  printf '%s' "$OIDC_CLIENT_ID" >oidc-client-id
  openssl rand -base64 32 | tr -- '+/' '-_' | tr -d '\n' >oidc-cookie-secret
  kubectl -n "$NS" create secret generic ferrum-postgres-credentials --from-file=postgres-password=pg-password
  kubectl -n "$NS" create secret generic ferrum-edge-credentials --from-file=admin-jwt-secret \
    --from-file=cp-dp-grpc-jwt-secret --from-file=basic-auth-hmac-secret --from-file=metrics-bearer-token
  kubectl -n "$NS" create secret generic ferrum-edge-db --from-file=url=edge-db-url
  kubectl -n "$NS" create secret generic ferrum-foundry-credentials \
    --from-file=jwt-secret=admin-jwt-secret --from-file=trusted-proxy-secret
  kubectl -n "$NS" create secret generic ferrum-foundry-oauth2-proxy --from-file=client-id=oidc-client-id \
    --from-file=client-secret=oidc-client-secret --from-file=cookie-secret=oidc-cookie-secret
  kubectl -n "$NS" create secret generic ferrum-nexus-credentials --from-file=secret-key=nexus-secret-key \
    --from-file=admin-jwt-secret --from-file=bootstrap-token=nexus-bootstrap-token
  kubectl -n "$NS" create secret generic ferrum-nexus-db --from-file=url=nexus-db-url
  kubectl -n "$NS" create secret tls foundry-tls --cert="$FOUNDRY_CERT" --key="$FOUNDRY_KEY"
  kubectl -n "$NS" create secret tls portal-tls --cert="$PORTAL_CERT" --key="$PORTAL_KEY"

  SVC=ferrum-edge-ferrum-gateway-admin
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 365 -subj "/CN=ferrum admin CA" \
    -keyout ca.key -out ca.crt -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$SVC" -keyout tls.key -out tls.csr
  printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:%s,DNS:%s.%s,DNS:%s.%s.svc,DNS:%s.%s.svc.cluster.local,DNS:localhost,IP:127.0.0.1\n' \
    "$SVC" "$SVC" "$NS" "$SVC" "$NS" "$SVC" "$NS" >server.ext
  openssl x509 -req -in tls.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 365 -extfile server.ext -out tls.crt
  kubectl -n "$NS" create secret generic ferrum-edge-admin-tls --type=kubernetes.io/tls \
    --from-file=tls.crt --from-file=tls.key --from-file=ca.crt
  cd ..

  kubectl -n "$NS" get secret foundry-tls portal-tls
  P=kubernetes/helm/values-profiles/api-management
  helm install ferrum-postgres kubernetes/helm/charts/bastion-postgres -n "$NS" -f "$P/ferrum-postgres.yaml" --wait
  helm install ferrum-edge kubernetes/helm/vendor/ferrum-gateway-v1.7.0 -n "$NS" -f "$P/ferrum-edge.yaml" --wait
  helm install ferrum-foundry kubernetes/helm/charts/ferrum-foundry -n "$NS" -f "$P/ferrum-foundry.yaml" --wait
  helm install ferrum-nexus kubernetes/helm/charts/ferrum-nexus -n "$NS" -f "$P/ferrum-nexus.yaml" \
    --set image.repository="${NEXUS_REF%@*}" --set image.digest="${NEXUS_REF#*@}" --wait

  kubectl -n "$NS" exec deploy/ferrum-edge-ferrum-gateway -- /app/ferrum-edge health --tls --tls-no-verify --host 127.0.0.1
  echo "installed"
)
```

If it does not end with `installed`, read the last error. `create secret` and `helm install` refuse what
already exists, so remove what the attempt left, or the namespace, before you run the block again.
Keep `secrets/` out of Git, or use ExternalSecrets. `tests/release/test_kubernetes_docs.py` runs
this block against stand-ins for `kubectl`, `helm` and the image build: it proves the order, the
Secrets and the contexts, not the deployment.

## Plain manifests (`manifests/`)

- `namespace.yaml`: Namespace `ferrum` with Pod Security `restricted` (enforce/warn/audit). Every
  chart here runs under it (verified on kind).
- `networkpolicy-baseline.yaml`: default-deny ingress for the namespace; the charts add their own
  allow rules. `networkpolicy-egress-example.yaml`: optional egress lockdown for Foundry.
  `networkpolicy-distributed-cp-grpc.yaml`: for the `distributed` profile, admits data-plane pods to
  the CP's gRPC port only (never its admin port).
- `resourcequota-example.yaml`, `limitrange-example.yaml`: starting points, sized for the
  api-management profile. A `LoadBalancer` Service also takes one NodePort per port from
  `services.nodeports` (the gateway Service has one port, two with frontend TLS, three with HTTP/3);
  the example allows two load balancers with three ports each. Raise both values for more Services.
- `rbac/edge-k8s-secret-sources.yaml`: only for `k8s://` secret sources; no product uses Leases.
- `externalsecrets/`: External Secrets Operator (`external-secrets.io/v1`) stores for AWS Secrets
  Manager, Azure Key Vault, Google Secret Manager and Vault/OpenBao (all named `bastion-secrets`),
  plus `externalsecrets.yaml` producing every fixed Secret name (each remote secret is a JSON object /
  KV entry keyed like the Kubernetes Secret): `ferrum-cp-grpc-ca` with `data`, which copies only
  `ca.crt`, and all others with `dataFrom.extract`.
- **SOPS**: if you prefer encrypted Secrets in Git, encrypt only `data`/`stringData`
  (`sops --encrypt --encrypted-regex '^(data|stringData)$'`) with age or a cloud KMS. Flux decrypts
  natively (`spec.decryption.provider: sops` on the Kustomization, see `gitops/flux`); Argo CD has no
  built-in SOPS support and needs a config-management plugin (e.g. KSOPS). Never commit plaintext.
- `gateway-api/`: **experimental**, unqualified example of a Ferrum-served Gateway (requires the
  ferrum-mesh control plane and the experimental v1.5.1 CRDs). For Foundry/Nexus behind any other
  Gateway implementation, use the bridge charts' `httpRoute` values.

## Kustomize (`kustomize/`)

`base/ferrum-gateway.yaml` is `helm template` output of the vendored chart with
`kustomize/base-values.yaml` (database mode, admin TLS, 2 replicas). Regenerate it after changing
the values or re-vendoring: `kubernetes/kustomize/regenerate-base.sh` (`--check` fails when stale;
`static.sh` runs it). Overlays: `dev` (1 replica, smaller resources, no PDB) and `prod` (3 replicas,
larger resources, PDB `minAvailable: 2`, zone and hostname topology spread). Build with
`kubectl kustomize kubernetes/kustomize/overlays/prod`. Secrets are not part of the base.

## GitOps and the ownership boundary

`gitops/argocd` (AppProject, Application, ApplicationSet) and `gitops/flux` (GitRepository,
Kustomizations, HelmReleases) deploy the rendered charts and values from **your** deployment repo.

- Argo CD or Flux owns the **sync** of the Bastion-rendered application releases once you hand them
  over. Do not also run `deploy.sh`, `ferrum-bastion deploy` or plain `helm` against the same release:
  never point two tools at one release.
- **GitForgeOps (or you) owns gateway resources** (proxies, consumers, upstreams, plugin configs).
  Neither Bastion nor these GitOps examples manage them (ADR-0005).
- Secrets stay out of Git (Bastion CLI, ExternalSecrets, or SOPS with Flux).
- Flux `valuesFiles` drop the chart's own `values.yaml` unless listed, so the examples list it first.

## Tests and qualification

- `tests/e2e/kubernetes/static.sh`: vendored-chart verification, `helm lint --strict` (every
  `ci/*.yaml`), `helm template` of every profile and the e2e overrides, the HTTP/3 port rule on every
  render that publishes a UDP port, 13 negative renders plus 3 HTTP/3 port mismatches that must be
  flagged, kustomize freshness and builds, and kubeconform `-strict` for all of it plus `manifests/`
  and `gitops/` (CRDs from the datreeio CRDs-catalog; nothing skipped).
- `tests/e2e/kubernetes/run.sh` (`make e2e-kind`): a throwaway kind cluster running the
  api-management profile (database-mode Edge with admin TLS and 2 replicas, Foundry trusted-proxy,
  Nexus on PostgreSQL, evaluation PostgreSQL) with assertions on readiness, digests, CLI health,
  verified admin TLS, a proxied request through both replicas, NetworkPolicy, Foundry auth, Nexus
  health, no-op upgrade and uninstall. A second Edge release (`ferrum-edge-h3`, profile
  `gateway-http3`) checks HTTP/3. The non-root pod binds 443 and the Service TCP and UDP ports equal
  `FERRUM_PROXY_HTTPS_PORT`. A verified-TLS request through the Service returns an `Alt-Svc` port
  equal to the Service UDP port. A QUIC packet sent to the Service UDP port gets a QUIC Version
  Negotiation reply. Evidence goes to `tests/e2e/kubernetes/.work/evidence/`;
  recorded runs are in [`tests/e2e/kubernetes/RESULTS.md`](../tests/e2e/kubernetes/RESULTS.md).

Not proven by any test: oauth2-proxy against a real IdP (configuration validated with
`oauth2-proxy --config-test` only), the `enterprise`, `distributed`, `ai-gateway`, `gateway` and
`local` profiles on a cluster, a full QUIC handshake and HTTP/3 request (no pinned HTTP/3 client in
the e2e; the Version Negotiation reply only proves a QUIC endpoint answers on that UDP port), a
mixed-protocol `LoadBalancer`, Nexus SQLite + PVC, ServiceMonitor scraping, the Gateway API example,
ExternalSecrets against real providers, Argo CD/Flux syncs, and any managed Kubernetes service.

## Upstream gaps to propose

See also `docs/upstream-proposals.md`.

1. Publish `ferrum-gateway` and `ferrum-mesh` as signed OCI charts with each release (removes
   vendoring).
2. Add `image.digest` to the gateway chart and per-variant digests to the mesh chart (since Edge 1.6.0
   both take a digest in the tag only).
3. `ferrum-edge health`: accept a CA bundle (or honor `FERRUM_ADMIN_TLS_*` trust) so in-pod checks
   can verify private-CA admin certificates instead of requiring `--tls-no-verify`.
4. Official Helm charts for Foundry and Nexus (the bridge charts here can be adopted), and a
   published, signed Nexus image.
5. Optional Gateway API/Ingress templates or documented pairing for the gateway chart outside mesh.
6. Gateway chart: document the `net.ipv4.ip_unprivileged_port_start` sysctl for serving 443 without
   root. (The v1.4.0 chart advertises the published Service port for HTTP/3.)
