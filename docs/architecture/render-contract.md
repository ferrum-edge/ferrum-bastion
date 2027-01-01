# Render contract

This is the binding interface between the `ferrum-bastion` CLI and the native deployment
bundles in this repository (Compose, Helm/Kubernetes, Ansible, Terraform/OpenTofu). The CLI
never contains deployment logic that a native tool already provides: it validates a
`ferrum-stack.yaml`, resolves exact artifacts from the catalog, and writes **parameter files**
for native bundles. Every bundle must remain usable on its own with hand-written parameters.

Change this document in the same pull request as any change to an interface it describes.

## 1. Rendered output layout

`ferrum-bastion render --env <environment> [--out rendered]` writes one directory per target:

```
rendered/<stack>/<environment>/<target>/
  bastion.render.json        # metadata: stack, environment, target, suite, lock digest,
                             # identity (what destroy acts on: compose project, kube context
                             # and namespace, VM inventory file, infrastructure provider and
                             # blueprint), generator version, and sha256 of every file written;
                             # `applicationSuite` when an infrastructure-only run under another
                             # suite kept the application files: the suite those came from
  README.md                  # how to apply this directory WITHOUT Bastion (exact commands)
  <bundle files>             # copied verbatim from the repository bundle (embedded in the CLI); Compose
                             # files name the third-party images the lock pins (ADR-0012)
  <parameter files>          # generated, listed per target type below
```

Rules:

- Output is deterministic: identical inputs (stack file, lockfile, CLI version) produce
  byte-identical output. Maps are written with sorted keys; no timestamps in files.
- **No secret value is ever written into `rendered/`.** Secret material is resolved at deploy time
  into the target's secret store (Kubernetes Secret, host env file with mode 0600, or a runtime
  directory under `.bastion/run/` that the CLI deletes after use).
- Every generated resource that supports labels or tags carries ownership labels (section 7).

## 2. Compose target (`containers/compose/`)

Bundle files: `compose.yaml`, its `compose.*.yaml` overlays and the `config/` they reference. The compose file is static and
selects services with Compose profiles. All tunables come from `bastion.env` (non-secret) and
per-service secret env files in `BASTION_SECRETS_DIR` (outside `rendered/`).

Generated parameter file: `bastion.env` (`KEY=value`, sorted). Variables:

| Variable | Meaning | Default in bundle |
|---|---|---|
| `COMPOSE_PROJECT_NAME` | `<stack>_<environment>` (stack and environment are DNS labels, so `_` cannot occur in either and distinct pairs never share a project; overridable with `compose.projectName`) | required |
| `COMPOSE_PROFILES` | comma list from: `edge`, `postgres`, `foundry`, `nexus` | `edge` |
| `COMPOSE_FILE` | the Compose files to load; written only with `products.edge.http3`, as `compose.yaml:compose.http3.yaml`. The overlay publishes UDP on the HTTPS port | unset (`compose.yaml`) |
| `BASTION_SECRETS_DIR` | absolute path holding the secret env files below | required |
| `BASTION_STACK`, `BASTION_ENVIRONMENT` | written to `com.ferrumedge.bastion.*` labels | required |
| `BASTION_TARGET` | the target's name, written to the label `com.ferrumedge.bastion.target` | empty |
| `BASTION_BIND_ADDRESS` | host address for published ports | `127.0.0.1` |
| `BASTION_NETWORK_SUBNET` | subnet of the private compose network (the CLI renders `compose.networkSubnet`, or `10.231.<n>.0/24` derived from the project name) | `10.231.0.0/24` |
| `FERRUM_EDGE_IMAGE` | `repo@sha256:...` (digest-pinned) | required |
| `FERRUM_EDGE_MODE` | `file` or `database` | `file` |
| `FERRUM_EDGE_NAMESPACE` | Edge `FERRUM_NAMESPACE` | `ferrum` |
| `FERRUM_EDGE_LOG_LEVEL` | Edge `FERRUM_LOG_LEVEL` | `warn` |
| `FERRUM_EDGE_HTTP_PORT` / `FERRUM_EDGE_HTTPS_PORT` | proxy ports, identical on host and in the container (Edge listens on them; HTTP/3 `Alt-Svc` advertises `FERRUM_PROXY_HTTPS_PORT`, so the public and listener ports must match) | `8000` / `8443` |
| `FERRUM_EDGE_ADMIN_PORT` | host port for the admin API, always bound to 127.0.0.1 (container port 9000) | `9000` |
| `FERRUM_EDGE_ENABLE_HTTP3` | Edge `FERRUM_ENABLE_HTTP3`: `true` switches the HTTP/3 listener on, which starts only with frontend TLS. It does not publish the UDP port: that takes `COMPOSE_FILE` above | `false` |
| `FERRUM_EDGE_BACKEND_ALLOW_IPS` | Edge `FERRUM_BACKEND_ALLOW_IPS` (`both`, `private`, `public`); written only when `products.edge.backendAllowIps` is set | `both` |
| `FERRUM_EDGE_CONFIG_FILE` | host path of the file-mode resources document (file mode) | `./config/resources.yaml` |
| `FERRUM_FOUNDRY_IMAGE` / `FERRUM_FOUNDRY_PORT` | Foundry image (digest) and host port | — / `3000` |
| `FERRUM_NEXUS_IMAGE` / `FERRUM_NEXUS_PORT` / `FERRUM_NEXUS_PUBLIC_URL` | Nexus image, host port, public origin | — / `8787` / `http://127.0.0.1:8787` |
| `FERRUM_NEXUS_IMAGE_ID` | image ID recorded for a locally built `FERRUM_NEXUS_IMAGE`; not read by Compose, `deploy` compares it with the tag before `up` (BST-2006) | unset |
| `FERRUM_NEXUS_DB_DRIVER` | `sqlite` or `postgres` | `sqlite` |
| `FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS` | Nexus `NEXUS_ALLOW_PRIVATE_UPSTREAMS`; written only when `products.nexus.allowPrivateUpstreams` is set | `true` (evaluation) |
| `POSTGRES_IMAGE` | digest-pinned postgres image | `postgres:16-alpine@sha256:…` |

Secret env files (created by the CLI with mode 0600 in `BASTION_SECRETS_DIR`; documented in the
bundle README for manual use):

| File | Keys |
|---|---|
| `edge.env` | `FERRUM_ADMIN_JWT_SECRET`, `FERRUM_BASIC_AUTH_HMAC_SECRET`, `FERRUM_METRICS_BEARER_TOKEN`, and `FERRUM_DB_URL` (database mode); `FERRUM_ADMIN_JWT_VIEWER_SECRET` with `spec.secrets.edgeAdminJwtViewer`; `FERRUM_FRONTEND_TLS_CERT_SOURCE` and `FERRUM_FRONTEND_TLS_KEY_SOURCE` (inline PEM) with `products.edge.frontendTls`; `FERRUM_ADMIN_READ_ONLY` when `products.edge.admin.readOnly` is set and `FERRUM_ADMIN_JWT_AUDIENCE` when `admin.jwtAudience` is set |
| `postgres.env` | `POSTGRES_PASSWORD`, `POSTGRES_USER`, `POSTGRES_DB`, `NEXUS_DB_NAME`, `NEXUS_DB_PASSWORD` |
| `foundry.env` | `FERRUM_JWT_SECRET` (= Edge admin JWT secret), `FERRUM_BFF_AUTH_TOKEN` (static auth), `FERRUM_TRUSTED_PROXY_SECRET` (with `spec.secrets.foundryTrustedProxy`; only `compose.production.yaml`, applied by hand, reads it), `FERRUM_JWT_AUDIENCE` (= `admin.jwtAudience`, when set) |
| `nexus.env` | `NEXUS_SECRET_KEY`, `FERRUM_ADMIN_JWT_SECRET`, `NEXUS_BOOTSTRAP_TOKEN`, `NEXUS_DB_URL` (postgres), `FERRUM_ADMIN_JWT_AUDIENCE` (= `admin.jwtAudience`, when set); with `products.nexus.smtp`: `NEXUS_SMTP_HOST`, `NEXUS_SMTP_PORT` (default `587`), `NEXUS_SMTP_SECURE` (default `false`), `NEXUS_EMAIL_FROM`, and with `smtp.username` `NEXUS_SMTP_USER` and `NEXUS_SMTP_PASSWORD` |

The admin settings and the mail relay settings (except `NEXUS_SMTP_PASSWORD`) are not secret; they
live in the env files because the bundle sets none of them in `environment`, where a blank or
default entry would override a value kept in the file. The generated `README.md` lists them with
their values (`FERRUM_ADMIN_READ_ONLY=true`, `NEXUS_SMTP_HOST=mail.example.com`), so a bundle
applied without Bastion keeps them; `NEXUS_SMTP_PASSWORD`, like every secret, is listed by name only.
`products.edge.admin.allowedCidrs` is refused on compose targets (BST-3110): the bundle fixes the
admin allowlist to loopback and the private network.

Service names (stable, used by `status`/`verify`): `edge`, `postgres`, `foundry`, `nexus`
(plus one-shot helpers suffixed `-init`). Health checks: Edge `ferrum-edge health`, Foundry
`/api/health/ready`, Nexus `/api/health`.

## 3. Kubernetes target (`kubernetes/`)

Releases, installed in this order (Helm release names are fixed):

| Order | Release | Chart | Notes |
|---|---|---|---|
| 0 | `ferrum-postgres` | `kubernetes/helm/charts/bastion-postgres` (evaluation only) | only when a database has `ownership: managed` on a kubernetes target; refused in protected environments (use a referenced managed cloud database) |
| 1 | `ferrum-edge` (or `ferrum-cp` + `ferrum-dp` for `cp-dp`) | the vendored upstream `ferrum-gateway` chart the lock names (the Edge version's `charts[].vendoredPath`, under `kubernetes/helm/vendor/`; BST-4111 otherwise) | values written by the CLI |
| 2 | `ferrum-foundry` | `kubernetes/helm/charts/ferrum-foundry` (Bastion bridge chart) | |
| 3 | `ferrum-nexus` | `kubernetes/helm/charts/ferrum-nexus` (Bastion bridge chart) | |

The charts are copied to `helm/charts/` and `helm/vendor/`. Generated parameter files:
`values/<release>.yaml`; `manifests/` for objects the charts do not own, each file only when the
target needs it (`namespace.yaml`, `certificates.yaml`, `external-secrets.yaml`,
`network-policies.yaml`; the coordination Lease has no file); `deploy.sh`, containing the exact
`helm upgrade --install` commands in order; and `uninstall.sh`. Every value it takes
from the stack (context, kubeconfig, namespace, file and release names) is a single-quoted shell
literal, never shell source: `kubernetes.context` is free text, so it is assigned on its own line
after `KUBE_CONTEXT`, not as the default of a parameter expansion.

Ownership (section 7) on Kubernetes:

- Every release is installed with `helm upgrade --install --labels <ownership labels>` (Helm
  release labels, Helm 3.13 or later). A release of the same name without those labels is not
  upgraded: adopting existing releases is not implemented.
- With `createNamespace` (default true) the namespace is created when absent and updated only when
  it carries this stack environment's ownership labels; any other existing namespace is refused
  (set `kubernetes.createNamespace: false` to deploy into a namespace Bastion did not create; the
  namespace object is then never modified or deleted). `deploy.sh` applies the same check.
- Secrets, the file-mode ConfigMap and the coordination Lease `bastion.<stack>.<environment>`
  carry the labels; a same-named Secret or ConfigMap without them is never overwritten or adopted.
- The CLI's first step for a Kubernetes target, `preflight`, is read-only: it checks the namespace,
  every release, every managed Secret, the ConfigMap and the ExternalSecrets and Certificates of
  `manifests/` for the labels before anything changes (BST-5301 to BST-5305), and refuses a
  Secret one of those would write that its controller did not write for Bastion's object
  (BST-5306). The objects of `manifests/` are then created or updated one by one with the same
  checks, never applied blindly. The Lease is renewed before every later step. The standalone
  `deploy.sh` makes the same release, ConfigMap, ExternalSecret and Certificate checks (and those
  of the Secrets they write) before it changes anything: a release is refused when
  `helm list --filter '^(<name>)$'` shows it (in any state) and the same listing with
  `--selector <ownership labels>` does not (a failed listing stops the script), and it is listed
  again right before its `helm upgrade --install`. Absent ExternalSecrets and Certificates, and the
  resources ConfigMap (built with the ownership labels), are created with `kubectl create` (an
  existing object is never replaced), checked again, and only then updated with server-side apply;
  the script stops with the BST-5302, BST-5304, BST-5305 or BST-5306 message instead of taking one
  over.
- `destroy` takes the Lease, then removes only releases returned by
  `helm list --selector <ownership labels>` that belong to the layout (nothing at all when that
  listing fails), PVCs only of such `ferrum-postgres`/`ferrum-nexus` releases, and other objects
  (the ExternalSecrets and Certificates of `manifests/` with the Secrets their controllers wrote
  for them, Secrets, ConfigMap, namespace) by name after reading their labels. A namespace is deleted
  (`--delete-data`) only when nothing without the labels remains in it.

### 3.1 `ferrum-gateway` (upstream) keys the CLI sets

`mode`, `image.repository`, `image.tag` (`"v1.0.1@sha256:<digest>"` — the schema rejects
`image.digest`), `image.pullSecrets`, `replicaCount`, `ferrumNamespace`, `resources`, `admin.bindAddress`,
`admin.allowedCidrs`, `admin.service.enabled`, `admin.jwtSecret.existingSecret.{name,key}`,
`admin.allowInsecureHttp` (plaintext admin API for Foundry or Nexus without `admin.allowedCidrs`),
`grpc.jwtSecret.existingSecret.{name,key}`, `grpc.allowPlaintext` (cp-dp without gRPC TLS),
`database.type`,
`database.existingSecret.{name,urlKey}`, `file.inlineConfig` / `file.existingConfigMap`,
`dp.cpGrpcUrls`, `dp.configMaxStaleSeconds`, `dp.configStaleAction`, `tls.admin.*`, `tls.frontend.*`, `tls.cpGrpc.*`, `tls.dpGrpc.*`, `ports.adminHttp`,
`service.type`, `service.annotations`, `env` (non-reserved names only, e.g. `FERRUM_ENABLE_HTTP3`,
`FERRUM_LOG_LEVEL`, `FERRUM_BACKEND_ALLOW_IPS`, `FERRUM_BASIC_AUTH_HMAC_SECRET` is NOT allowed
here — it is delivered through `extraEnv` with `valueFrom.secretKeyRef`), `extraEnv`,
`networkPolicy.*`, `metrics.*`, `commonLabels`, `podLabels`, `podAnnotations`
(`bastion.ferrumedge.com/db-ownership` with a database, `bastion.ferrumedge.com/config-sha256` in file
mode: a change of either rolls the pods). With the profiles `enterprise` and `air-gapped` also
`podDisruptionBudget.*` and `topologySpreadConstraints`. With `products.edge.http3`, also
`ports.proxyHttps` and `service.httpsPort`, both `443`, and `podSecurityContext.sysctls`
(`net.ipv4.ip_unprivileged_port_start`, so the non-root process can bind 443), except on
`ferrum-cp`, which has no proxy listener.

The values schema is strict (`additionalProperties: false`); the CLI validates generated values
against the vendored `values.schema.json` before writing them.

### 3.2 Bridge chart `ferrum-foundry` values (the CLI sets no others)

```yaml
image: {repository: "", digest: "", pullPolicy: IfNotPresent, pullSecrets: []}
replicaCount: 2
edge:
  adminUrl: ""                 # https://ferrum-edge-ferrum-gateway-admin.<ns>.svc:9443
  allowInsecureHttp: false     # true without Edge admin TLS
  caSecret: {name: "", key: ca.crt}
  jwtAudience: ""
  jwtNamespaces: ""            # the Edge namespace
auth:
  mode: trusted-proxy          # or static (refused by the chart unless allowInsecureStatic=true)
  allowInsecureStatic: false
  existingSecret: ""           # keys: jwt-secret, trusted-proxy-secret | bff-auth-token
oauth2Proxy:
  enabled: false
  image: {repository: "", digest: ""}
  existingSecret: ""           # keys: client-id, client-secret, cookie-secret
  issuerUrl: ""
  redirectUrl: ""              # https://<public host>/oauth2/callback (validated: BST-3086)
  emailDomains: []             # at least one (validated: BST-3086)
  role: viewer                 # foundry.oidc.role (viewer | operator | admin)
  roleClaim: ""                # foundry.oidc.roleClaim, when set
  namespaces: ""               # the Edge namespace, unless foundry.oidc.namespacesClaim is set
  namespacesClaim: ""          # foundry.oidc.namespacesClaim, when set
service: {type: ClusterIP, port: 80}
resources: {}
commonLabels: {}
networkPolicy: {enabled: true, allowedNamespaceSelectors: [], allowedPodSelectors: []}
```

A key the CLI leaves out keeps the chart's default.

### 3.3 Bridge chart `ferrum-nexus` values (the CLI sets no others)

```yaml
image: {repository: "", digest: "", pullPolicy: IfNotPresent, pullSecrets: []}
edge:
  adminUrl: ""
  allowInsecureHttp: false     # true without Edge admin TLS
  caSecret: {name: "", key: ca.crt}
  namespace: ferrum            # must equal Edge FERRUM_NAMESPACE
  jwtAudience: ""
  gatewayPublicUrl: ""
publicUrl: ""                  # NEXUS_PUBLIC_URL
trustedProxies: ""             # NEXUS_TRUSTED_PROXIES
allowPrivateUpstreams: false   # NEXUS_ALLOW_PRIVATE_UPSTREAMS (products.nexus.allowPrivateUpstreams)
database:
  driver: sqlite               # sqlite|postgres|mysql|mongodb
  existingSecret: ""           # key: url  (not used for sqlite)
persistence: {enabled: true, size: 1Gi, storageClass: ""}   # sqlite only
existingSecret: ""             # keys: secret-key, admin-jwt-secret, optional bootstrap-token, smtp-password
secretKeySecret: ""            # never in the values file; see below
podAnnotations: {}             # bastion.ferrumedge.com/db-ownership, except with sqlite
smtp: {host: "", port: 587, secure: false, user: "", from: "", passwordSecret: {name: "", key: smtp-password}}
service: {type: ClusterIP, port: 80}
resources: {}
commonLabels: {}
networkPolicy: {enabled: true, allowedNamespaceSelectors: [], allowedPodSelectors: []}
```

`secretKeySecret` is set only when the Nexus key comes from an `externalSecret` reference: `deploy` and
`deploy.sh` copy the verified key into the immutable Secret `ferrum-nexus-key-<id>`, where `<id>` is the
first 12 lowercase hex characters of the key's SHA-256, and pass its name with
`--set secretKeySecret=...`.

`replicaCount` is fixed at 1 and `strategy` is `Recreate` (one active writer, upstream rule).

### 3.3a Bridge chart `bastion-postgres` values (evaluation only)

```yaml
image: {repository: docker.io/library/postgres, digest: "sha256:..."}   # the image the suite pins (ADR-0012)
existingSecret: ferrum-postgres-credentials   # key: postgres-password
databases: [ferrum, nexus]                     # missing ones are created at every pod start
persistence: {enabled: true, size: 2Gi, storageClass: ""}
resources: {}
commonLabels: {}
```

Service DNS: `ferrum-postgres.<namespace>.svc:5432`. The CLI builds the `url` keys of
`ferrum-edge-db` / `ferrum-nexus-db` from it (`?sslmode=disable` inside the cluster network).

### 3.4 Secrets on Kubernetes

The CLI creates (or adopts, if `kubernetes:` refs are used) these Secrets before installing
charts; names are fixed per release:

| Secret | Keys |
|---|---|
| `ferrum-edge-credentials` | `admin-jwt-secret`, `cp-dp-grpc-jwt-secret`, `basic-auth-hmac-secret`, `metrics-bearer-token`, optional `admin-jwt-viewer-secret` (`FERRUM_ADMIN_JWT_VIEWER_SECRET`) |
| `ferrum-edge-dp-credentials` | `admin-jwt-secret` (`spec.secrets.edgeDpAdminJwt`): the `dp` release's `FERRUM_ADMIN_JWT_SECRET`, never the control plane's |
| `ferrum-edge-db` | `url` |
| `ferrum-edge-admin-tls` | `tls.crt`, `tls.key`, `ca.crt` (SANs include the admin Service DNS names, `localhost`, `127.0.0.1`) |
| `ferrum-edge-frontend-tls` | `kubernetes.io/tls`: `tls.crt`, `tls.key` (proxy listener certificate; required for HTTPS and HTTP/3) |
| `ferrum-cp-grpc-tls` | `tls.crt`, `tls.key`, `ca.crt` (cp-dp only, generated or cert-manager `grpcTls`; mounted by `ferrum-cp` as the gRPC server certificate; SAN is the CP gRPC Service DNS name) |
| `ferrum-cp-grpc-ca` | `ca.crt` only (cp-dp only, generated `grpcTls`; mounted by `ferrum-dp` as the CA) |
| `ferrum-foundry-credentials` | `jwt-secret`, `trusted-proxy-secret` or `bff-auth-token` |
| `ferrum-foundry-oauth2-proxy` | `client-id`, `client-secret`, `cookie-secret` |
| `ferrum-nexus-credentials` | `secret-key`, `admin-jwt-secret`, optional `bootstrap-token` (only with `spec.secrets.nexusBootstrapToken`; the chart's reference is `optional: true`), optional `smtp-password` (with `spec.secrets.nexusSmtpPassword`; the chart refers to it only with `products.nexus.smtp.username`) |
| `ferrum-nexus-db` | `url` |
| `ferrum-postgres-credentials` | `postgres-password` (evaluation database only) |

With `externalSecret` refs the CLI renders `ExternalSecret` objects (external-secrets.io/v1)
targeting the same Secret names instead of creating Secrets itself. An omitted `storeKind` renders
as `ClusterSecretStore` and an omitted cert-manager `issuerRef.kind` as `ClusterIssuer`, the
schema defaults.

Clarification (CLI): the upstream chart mounts the whole `tls.dpGrpc` Secret into data-plane pods,
so mounting `ferrum-cp-grpc-tls` there would also hand every data plane the control plane's
private key. With generated gRPC TLS the CLI therefore creates a second Secret
`ferrum-cp-grpc-ca` (key `ca.crt` only, copied from `ferrum-cp-grpc-tls`, again when a deployment
finds that it does not hold that CA) and points `ferrum-dp` at it; `ferrum-cp` mounts
`ferrum-cp-grpc-tls` as listed above.

The CLI cannot copy the CA for the other modes, so `ferrum-dp` mounts a Secret the operator names in
`products.edge.grpcTls.caKubernetesSecret` (key `ca.crt`, no private key):

| `grpcTls.mode` | `ferrum-cp` mounts (`tls.cpGrpc.secretName`) | `ferrum-dp` mounts (`tls.dpGrpc.secretName`) |
|---|---|---|
| `generated` | `ferrum-cp-grpc-tls` | `ferrum-cp-grpc-ca` |
| `cert-manager` | `ferrum-cp-grpc-tls` (the Certificate's Secret, which holds `tls.key`) | `caKubernetesSecret` (required) |
| `existing`, a Kubernetes target runs the control plane | `kubernetesSecret` | `caKubernetesSecret` (required) |
| `existing`, data planes of VM control planes only | none | `kubernetesSecret` (holds the CP CA, BST-3074), or `caKubernetesSecret`. Currently unreachable: `validate` refuses gRPC TLS on VM control planes (BST-3088) |

`validate` refuses a missing trust or server Secret (BST-3077) and a `caKubernetesSecret` that names
the server Secret, is set in `generated` mode or on another TLS source (BST-3078); `render` refuses
the same gaps (BST-4112) instead of falling back to plaintext or to the server Secret.

Data planes hold no other control-plane credential and have no network path to the control
plane's admin API (the data plane is not trusted to author configuration):

- `ferrum-dp` reads its `admin.jwtSecret` from `ferrum-edge-dp-credentials` (`edgeDpAdminJwt`,
  which `validate` requires to differ from `edgeAdminJwt`, `edgeCpDpJwt` and `edgeAdminJwtViewer`),
  never from `ferrum-edge-credentials/admin-jwt-secret`, the key that signs admin tokens for the
  control plane. It gets no `FERRUM_ADMIN_JWT_VIEWER_SECRET`, and a target that runs only data planes
  gets neither key in its `ferrum-edge-credentials`. `verify` probes its health over plaintext
  loopback.
- `ferrum-dp` sets no `tls.admin`: its admin API listens on loopback only (no admin Service, no
  NetworkPolicy peer), so it never mounts `ferrum-edge-admin-tls` and its private key.
- `ferrum-cp`'s `networkPolicy.allowedPodSelectors` lists Foundry and Nexus only (the chart admits
  every listed peer to the admin and gRPC ports together). `manifests/network-policies.yaml` holds
  the NetworkPolicy `ferrum-cp-grpc-from-dp`, which admits `ferrum-dp` pods to the control plane's
  gRPC port (50051) and nothing else.

## 4. VM target (`ansible/`)

Bundle files, copied from `ansible/` to the top of the target directory: `playbooks/`, `roles/`,
`inventories/examples/`, `ansible.cfg`.
Generated parameter files: `inventory.yml` and `group_vars/all/bastion.yml` (plus
`group_vars/ferrum_cp/` and `group_vars/ferrum_dp/` in cp-dp mode). With `vm.inventoryFile` there is
no `inventory.yml` and the group variables go to `playbooks/group_vars/` instead: Ansible reads
`group_vars/` next to the inventory source or next to the playbook, and the external inventory
lives elsewhere. `group_vars/ferrum_dp/` carries `ferrum_edge_cp_grpc_urls` only when Bastion derives
it from inline control-plane `vm.hosts`; otherwise the external inventory sets it (an empty
generated value would override it). `products.edge.dataPlane.configMaxStaleSeconds` and
`configStaleAction`, when set, go to `group_vars/ferrum_dp/` as `ferrum_edge_dp_config_max_stale_seconds`
and `ferrum_edge_dp_config_stale_action`; the `ferrum_edge` role turns them into
`FERRUM_DP_CONFIG_MAX_STALE_SECONDS` / `FERRUM_DP_CONFIG_STALE_ACTION` on dp hosts only. It also
carries `ferrum_edge_dp_admin_jwt_ref` when `spec.secrets.edgeDpAdminJwt` is a native reference.

CP/DP gRPC on VM hosts is plaintext only. With `grpcTls.mode: disabled` (refused in protected
environments, BST-3033) `ferrum_edge_env` carries `FERRUM_CP_DP_GRPC_ALLOW_PLAINTEXT=true`, which Edge
requires on both the control plane and the data planes for plaintext CP/DP gRPC on a non-loopback
address (the Kubernetes path sets the chart's `grpc.allowPlaintext` instead). The CLI and the
`ferrum_edge` role install no gRPC server certificate or CA on VM hosts, so `validate` refuses any other
`grpcTls` mode for a VM target that runs a control plane (BST-3088).

Inventory groups: `ferrum_edge` (all gateway hosts), `ferrum_cp`, `ferrum_dp` (cp-dp mode),
`ferrum_foundry`, `ferrum_nexus`. Entry playbook: `playbooks/site.yml`. Other playbooks:
`playbooks/identify.yml` (read-only host identity), `playbooks/verify.yml`, `playbooks/drift.yml`,
`playbooks/upgrade.yml` (serial, health-gated), `playbooks/remove.yml`.

Variables the CLI writes (role defaults document the rest):

```yaml
bastion_stack: ""                 # labels and paths
bastion_environment: ""
bastion_target: ""                # recorded in bastion.json, with stack and environment
bastion_lock_digest: ""           # recorded in /etc/ferrum/bastion.json
bastion_environment_protected: false
ferrum_edge_version: "1.7.0"
ferrum_edge_install_method: binary          # binary | container
ferrum_edge_binary_url: ""                  # from the lock (release asset URL for the host arch)
ferrum_edge_binary_sha256: {x86_64: "", aarch64: ""}
ferrum_edge_image: ""                       # repo@sha256 (container method)
ferrum_edge_mode: file                      # file | database | cp | dp (per host via group vars)
ferrum_edge_namespace: ferrum
ferrum_edge_env: {}                         # non-secret FERRUM_* settings
ferrum_edge_secret_refs: {}                 # native references: {FERRUM_ADMIN_JWT_SECRET: {aws: "..."}}
ferrum_edge_secret_env_names: {}            # Edge variable -> BASTION_SECRET_ suffix; written only with edgeAdminJwtViewer
ferrum_edge_config_src: ""                  # file mode resources document on the controller
ferrum_edge_cp_grpc_urls: ""                # dp hosts
ferrum_edge_dp_admin_jwt_ref: {}            # dp hosts: native reference of their own admin JWT key
ferrum_foundry_image: ""
ferrum_foundry_auth_mode: trusted-proxy     # trusted-proxy | static
ferrum_foundry_allow_insecure_static_auth: false   # true with static
ferrum_foundry_env: {}                      # FERRUM_JWT_AUDIENCE, with admin.jwtAudience
ferrum_nexus_image: ""
ferrum_nexus_public_url: ""                 # with nexus.publicUrl or nexus.hostname
ferrum_nexus_db_driver: sqlite              # the engine of the Nexus database
ferrum_nexus_env: {}                        # NEXUS_ALLOW_PRIVATE_UPSTREAMS, admin JWT audience, mail relay
```

Variables the CLI passes with `-e` when it runs a playbook, each only when it applies. They are in no
generated file:

```yaml
# identify.yml and site.yml (deploy), remove.yml (destroy)
bastion_allowed_hosts: []                   # the only hosts the run may change
bastion_expected_host_ids: {}               # host -> machine identity of an earlier run
bastion_adopt_legacy_target_hosts: []       # hosts whose ownership record may lack the target name
# identify.yml and site.yml (deploy)
bastion_required_groups: []                 # groups that need an allowed host
bastion_allowed_nexus_hosts: []             # the exact members of ferrum_nexus
# remove.yml (destroy), and the identify.yml run before it
bastion_remove_confirm: ""                  # the environment name
bastion_remove_data: false                  # with --delete-data
bastion_remove_protected: false             # with --allow-protected
bastion_verify_remove_ownership: false      # identify.yml only: check the ownership of the hosts first
```

Secrets reach Ansible only through the controller process environment as
`BASTION_SECRET_<NAME>` (for example `BASTION_SECRET_EDGE_ADMIN_JWT`), read with
`lookup('ansible.builtin.env', ...)` in tasks marked `no_log: true`, and written to
`/etc/ferrum/<service>.secrets.env` (mode 0600, owner and group root; systemd reads it as root).
Edge may instead use its native `_AWS` / `_AZURE` / `_GCP` / `_VAULT` suffixes: a secret with such a
reference is not written to its secrets file. Foundry and Nexus still get the values they share with
Edge.

Data-plane hosts (`ferrum_edge_mode: dp`) hold no control-plane credential beyond the CP/DP gRPC
key. They never receive `FERRUM_DB_URL` or `FERRUM_ADMIN_JWT_VIEWER_SECRET`, as a value or a
reference, and their `FERRUM_ADMIN_JWT_SECRET` is a key of their own
(`BASTION_SECRET_EDGE_DP_ADMIN_JWT`, `spec.secrets.edgeDpAdminJwt`), which must differ from the
control plane's admin, viewer and CP/DP keys (BST-3045; the role checks the values it receives
too). A target that runs only data planes is not given `BASTION_SECRET_EDGE_DB_URL`,
`BASTION_SECRET_EDGE_ADMIN_JWT`, `BASTION_SECRET_EDGE_ADMIN_JWT_VIEWER` or any Foundry or Nexus
secret; a target that runs only control planes is not given `BASTION_SECRET_EDGE_DP_ADMIN_JWT`.

## 5. Terraform / OpenTofu (`terraform/`)

Bastion does not invent a cross-cloud abstraction. Each provider has small composable modules
under `terraform/modules/<provider>/<module>` and runnable root configurations ("blueprints")
under `terraform/blueprints/<blueprint>`. A target whose `infrastructure:` has
`ownership: managed` gets, in its rendered directory (section 1):

```
infrastructure/
  blueprints/<blueprint>/      # the working directory (root module) of every tofu/terraform command
    <blueprint files>          # copied
    bastion.auto.tfvars.json   # common variables below + spec `variables:` verbatim (+ Edge variables, below)
    backend.tf                 # only if the spec declares a backend; documented non-secret parameters only (BST-3023/3024)
  modules/<provider>/<module>/ # every module, copied: blueprints refer to ../../modules/
```

With `ownership: existing` nothing is rendered under `infrastructure/`.

Common variables every blueprint accepts (and may ignore if irrelevant). Bastion sets them; a value
in `infrastructure.variables` is refused (BST-3093):

| Variable | Type | Meaning |
|---|---|---|
| `stack_name` | string | metadata.name |
| `environment` | string | environment name |
| `target_name` | string | the target's name as a cloud label (lowercase letters, digits, `-`; at most 63), tagged `bastion-target` |
| `region` | string | the target's `region` (`spec.environments[].targets[].region`): the provider region or location. Written only when the target sets it. Every shipped blueprint requires it, and `validate`, `plan` and `render` do not check that: without it, `tofu plan` fails during `provision`, unless another OpenTofu/Terraform input supplies the region: a `TF_VAR_region` variable in the environment of `ferrum-bastion` is passed on, and the infrastructure then goes to that region. Always set the target's `region`. `infrastructure.backend.config.region` is the region of the state bucket and does not set it; `infrastructure.variables.region` is refused (BST-3093) |
| `labels` | map(string) | `metadata.labels` plus `managed-by = ferrum-bastion`, `bastion-stack` and `bastion-environment`. The blueprint adds the `bastion-target` tag from `target_name` |
| `ferrum_edge_image` | string | digest-pinned image reference |
| `ferrum_edge_version` | string | e.g. `1.0.1` |
| `ferrum_edge_binary_sha256` | map(string) | arch -> sha256 (VM blueprints installing the binary) |
| `enable_http3` | bool | open UDP on the HTTPS port end to end |

Provider-specific inputs (VPC IDs, instance types, CIDRs, zone names, ...) are passed through
from the stack file's `infrastructure.variables` unchanged, so customers configure the cloud in
its own vocabulary.

Edge variables of blueprints that install Edge (a `vm` target with managed infrastructure and no
`vm.hosts`/`vm.inventoryFile`), derived from `products.edge` and written after the pass-through
variables:

| Blueprint | Mode variable | Resources document |
|---|---|---|
| `aws-vm-fleet` | `edge_mode` | `resources_yaml` |
| `azure-vmss-fleet` | `mode` | `resources_yaml` |
| `gcp-mig-fleet` | `mode` | `resources_yaml` |

The mode variable is `products.edge.mode` (`file`, `database`; `cp-dp` becomes `dp` on a target
with `role: data-plane`, and cannot be blueprint-installed on any other role). A value for it in
`infrastructure.variables` must be the same (BST-3021). In file mode `resources_yaml` is the
content of `products.edge.configFile` (resolved relative to the stack file, as for every target
type); setting it in `infrastructure.variables` as well is refused (BST-3019). That content is
part of the rendered tfvars and so of `renderDigest` (section 6), which already covers the
resources document for every target type.

State: a protected environment with managed infrastructure needs a remote `backend` (s3, azurerm
or gcs; BST-3094). With local state, `destroy` refuses to report success when the state file is
missing although the history records a succeeded provision that no later destroy of the
target's infrastructure undid (BST-6301); with any backend, when the destroy plan deletes
nothing after such a provision (BST-6302). The CLI consumes one
blueprint output, `gateway_endpoints` (list of `{name, address, port, protocol}`), for `verify`
probes and the proxy URL. The blueprints also emit `database_url_secret_ref` (provider-native
secret reference, never the value) and `ansible_inventory` (map of group -> host list) for VM
fleets; the CLI does not read them (`status` shows the saved outputs as they are).

## 6. Plans and lockfiles

- `ferrum-stack.lock` (JSON, sorted keys) pins: suite id, `suiteCatalogSha256` (the suite file,
  without `upgradeFrom` and `upgradeEvidence`, the pinned entry of each member product,
  `dependencies.yaml` without its image list when the suite pins its own images, and
  `providers.yaml`; ADR-0012), the third-party images, per product the
  version, tag, commit, image digests, binary sha256 values, chart source+sha256 of the vendored
  tree, contracts version, the Bastion version that wrote it, and the sha256 of the normalized
  stack spec. `render`, `plan` and `deploy` refuse to run if the lock is missing or stale unless
  `--update-lock` is given (never implied in protected environments). They and `lock` also refuse a
  Nexus image known to come from another commit than the pinned one (BST-2006).
- `ferrum-bastion plan -o json` emits `{"apiVersion":"bastion.ferrumedge.com/v1alpha1","kind":"Plan", ...}`
  with `stack`, `environment`, `protected`, `lockDigest`, `renderDigest`, `waves[]`, `diagnostics[]`
  and ordered `steps[]`, each `{id, target, action, tool, command, dependsOn, ownership, destructive,
  wave}`. Paths below the stack directory appear relative to it (`./.bastion/...`). `renderDigest`
  is `sha256:` over the CLI version, the lock digest, every rendered file of the selected targets
  except `bastion.render.json` (stack-directory prefix replaced by `./`) and the Edge resources
  document Bastion mounts. The same inputs in two checkouts give byte-identical plan JSON, which is
  what `pipelines/scripts/bastion-deploy.sh` compares.

## 7. Ownership labels

| Where | Labels / tags |
|---|---|
| Kubernetes | `app.kubernetes.io/managed-by: ferrum-bastion` is NOT used (Helm sets `Helm`); instead `bastion.ferrumedge.com/stack`, `bastion.ferrumedge.com/environment`, `bastion.ferrumedge.com/ownership: managed` on objects Bastion creates and as Helm release labels (`helm upgrade --labels`) |
| Compose | `com.ferrumedge.bastion.stack`, `com.ferrumedge.bastion.environment`, `com.ferrumedge.bastion.ownership=managed`, `com.ferrumedge.bastion.target` (the target's name) |
| Cloud | `managed-by = ferrum-bastion`, `bastion-stack`, `bastion-environment`, `bastion-target` (the target name as a label), on the resources that support labels or tags |
| Hosts | `/etc/ferrum/bastion.json` records stack and environment. The Ansible roles also record the target and the lock digest. The cloud-init documents (blueprints, `vm/cloud-init/`) record no target |

Ownership values: `managed` (created and may be destroyed by Bastion), `referenced` (used, never
modified or destroyed), `external` (owned by another system such as GitForgeOps — Bastion must
not write to it). `destroy` only ever acts on `managed`.
