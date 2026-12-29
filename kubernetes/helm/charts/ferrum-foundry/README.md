# ferrum-foundry (Bastion bridge chart)

Deploys [Ferrum Foundry](https://github.com/ferrum-edge/ferrum-foundry) v1.5.0 (commit
`e50f3bc3a26ff9d82930c53483e20cc7bd8fce62`), the admin UI/BFF for Ferrum Edge. Upstream publishes
an image but no Helm chart; this chart is a thin Bastion-owned bridge that only maps documented
upstream settings (`server/config.ts`) to Kubernetes objects. Every environment variable it sets is
cited in `templates/deployment.yaml`.

It is usable without Bastion: install it with your own values file (examples below and in `ci/`).
`docs/architecture/render-contract.md`, section 3.2, lists most of the keys that the Bastion CLI sets;
`cli/src/render/kubernetes.rs` has all of them.

## What it renders

| Object | When |
|---|---|
| Deployment `<fullname>` (Foundry, optional oauth2-proxy sidecar) | always |
| Service `<fullname>` (port 80 -> 8080, or -> 4180 with the sidecar) | always |
| ServiceAccount | `serviceAccount.create` |
| PodDisruptionBudget | `podDisruptionBudget.enabled` and `replicaCount >= 2` |
| NetworkPolicy (ingress only, fail-closed) | `networkPolicy.enabled` (default) |
| ConfigMap, and with `topology: deployment` a Deployment + Service + PDB `<fullname>-oauth2-proxy` | `oauth2Proxy.enabled` |
| HTTPRoute (`gateway.networking.k8s.io/v1`) / Ingress | `httpRoute.enabled` / `ingress.enabled` |

`<fullname>` is the release name when it contains `ferrum-foundry` (Bastion uses release
`ferrum-foundry`).

## Required inputs

- `image.repository` and `image.digest` (`sha256:<64 hex>`): images are pinned by digest only; an
  empty digest or a tag in the repository fails the render.
- `edge.adminUrl`: the Edge admin API origin, e.g.
  `https://ferrum-edge-ferrum-gateway-admin.<namespace>.svc:9443`. `http://` is refused unless
  `edge.allowInsecureHttp=true` (disposable stacks only).
- `edge.caSecret.{name,key}` when the admin certificate is issued by a private CA (Bastion:
  `ferrum-edge-admin-tls`, key `ca.crt`). Only that key is projected into the pod.
- `auth.existingSecret` (Bastion: `ferrum-foundry-credentials`) with `jwt-secret` (must equal Edge
  `FERRUM_ADMIN_JWT_SECRET`) and `trusted-proxy-secret` (or `bff-auth-token` for static mode).

## Authentication modes

- `trusted-proxy` (default, production): an identity-aware proxy authenticates users and sends
  `X-Ferrum-Auth-Secret`, `X-Forwarded-User`, `X-Ferrum-Role` and optionally `X-Ferrum-Namespaces`.
  Either enable the bundled oauth2-proxy (`oauth2Proxy.enabled`, OIDC) or put your own proxy in
  front and set `externalIdentityProxy=true`. The bundled proxy strips client-supplied copies of all
  four headers, including `X-Ferrum-Namespaces` when no namespace source is configured; your own
  proxy must do the same. Exposing Foundry through Ingress/HTTPRoute without one
  of the two is refused.
- `static`: development only. Refused unless `auth.allowInsecureStatic=true`; also requires
  `replicaCount: 1` (sessions are in process memory) and `edge.jwtNamespaces`.

### Bundled oauth2-proxy (v7.15.6, pinned by digest)

oauth2-proxy itself injects the identity headers through its alpha configuration (no nginx):
client-supplied copies are replaced. Secret `oauth2Proxy.existingSecret` (Bastion:
`ferrum-foundry-oauth2-proxy`) holds `client-id`, `client-secret` and `cookie-secret`.

| Key | Default | Meaning |
|---|---|---|
| `oauth2Proxy.topology` | `sidecar` | `sidecar`: same pod, Foundry binds 127.0.0.1 and probes exec the image's node. `deployment`: separate Deployment; the NetworkPolicy admits Foundry traffic only from the proxy pods. |
| `oauth2Proxy.issuerUrl` / `redirectUrl` | required | https OIDC issuer; `https://<host>/oauth2/callback` |
| `oauth2Proxy.emailDomains` | required | at least one domain (`"*"` = any authenticated user) |
| `oauth2Proxy.userClaim` | `email` | claim sent as `X-Forwarded-User` |
| `oauth2Proxy.roleClaim` / `role` | `""` / `viewer` | role from a claim, or one fixed role for every user |
| `oauth2Proxy.namespacesClaim` / `namespaces` | `""` | required for non-admin roles |
| `oauth2Proxy.allowedGroups` | `[]` | restrict to IdP groups |
| `oauth2Proxy.cookieRefresh` | `1m` | refresh the session with the IdP once it is this old; a refused refresh (user disabled, removed from `allowedGroups`) ends it |
| `oauth2Proxy.cookieExpire` | `8h` | cookie lifetime after the last refresh; must be longer than `cookieRefresh` |

Sign-out ends the oauth2-proxy session only. The identity provider's own session stays, so the next
sign-in can succeed without a password (ferrum-foundry@v1.4.0 `docs/deployment.md`).

Revocation: a user disabled at the identity provider, or removed from an allowed group, loses
Foundry access at the session's next refresh, about `cookieRefresh` later. The refresh needs a
refresh token: some providers issue one only for an `offline_access` scope (add it to
`oauth2Proxy.scope`) or a client setting. Without one, oauth2-proxy re-verifies the stored ID token
at each refresh and the session ends when that token expires (typically 5 to 60 minutes), so
revocation takes up to the ID token lifetime. Limits of
cookie sessions (oauth2-proxy v7.15.6): a group change reaches Foundry at a refresh only when the
provider returns a new ID token with it (Keycloak, Microsoft Entra ID, Okta, Auth0 and Google do
for the `openid` scope); otherwise the session keeps the groups it started with until the provider
refuses the refresh, so remove access by disabling the user. A refresh extends the session, so its
longest life is the provider's refresh-token or SSO-session maximum. With strict single-use
refresh-token rotation and no reuse grace period, two requests that refresh at the same moment can
end the session (the user signs in again); allow a short reuse interval at the provider. A session
that grows past 4 kB at a refresh, and so changes from one cookie to several, can also end that
way.

The oauth2-proxy configuration is validated with `oauth2-proxy --config-test` for both topologies.
`tests/integration/foundry-oidc/run.sh` signs in through the rendered sidecar configuration with the
pinned image and a test OIDC provider, checks the headers Foundry receives, and checks that a session
is refreshed and ends once the provider disables the user; a full login against a real IdP is
**not** covered by the Bastion e2e (no IdP in kind).

## Bastion extensions (not in render contract 3.2; safe defaults)

`edge.allowInsecureHttp`, `edge.jwtNamespaces`, `auth.loginUrl`, `auth.logoutUrl`,
`oauth2Proxy.*` beyond the contract keys, `service.annotations`,
`networkPolicy.allowedNamespaceSelectors` / `allowedPodSelectors`, `nameOverride`,
`fullnameOverride`, `shutdownTimeoutMs` (10000), `terminationGracePeriodSeconds` (30, must exceed
the shutdown timeout), `externalIdentityProxy`, `serviceAccount`, `podDisruptionBudget`,
`podSecurityContext`, `securityContext`, `probes`, scheduling keys, `extraEnv` (names the chart
manages are refused), `httpRoute`, `ingress`. `values.schema.json` is strict: unknown keys fail.

## Security defaults

Non-root (65532), `readOnlyRootFilesystem`, `seccompProfile: RuntimeDefault`, all capabilities
dropped, no service-account token, RollingUpdate with `maxUnavailable: 0`.

**NetworkPolicy is fail-closed**: with both selector lists empty nothing in the cluster can reach
port 8080/4180. Add your ingress controller or Gateway namespace:

```yaml
networkPolicy:
  allowedNamespaceSelectors:
    - matchLabels: {kubernetes.io/metadata.name: ingress-nginx}
```

## Example (without Bastion)

```bash
kubectl -n ferrum create secret generic ferrum-foundry-credentials \
  --from-file=jwt-secret=./admin-jwt-secret --from-file=trusted-proxy-secret=./trusted-proxy-secret
helm upgrade --install ferrum-foundry kubernetes/helm/charts/ferrum-foundry -n ferrum \
  -f kubernetes/helm/values-profiles/api-management/ferrum-foundry.yaml
```

Health: `/api/health/live` (liveness, never calls Edge) and `/api/health/ready` (readiness, calls the
Edge admin API with a viewer JWT), so Foundry stays NotReady until Edge is reachable.

## Verification status

- Static: `helm lint --strict`, `helm template` for every profile, kubeconform, negative renders
  (`tests/e2e/kubernetes/static.sh`).
- kind e2e (`tests/e2e/kubernetes/run.sh`): trusted-proxy mode with 2 replicas, private-CA admin
  TLS, readiness against Edge, trusted-proxy session accepted/rejected. See
  `tests/e2e/kubernetes/RESULTS.md`.
