# Compose bundle (single host)

Docker Compose deployment of Ferrum Edge, with optional PostgreSQL (evaluation), Ferrum Foundry and
Ferrum Nexus. This directory is the bundle the `ferrum-bastion` CLI renders parameters for
(`docs/architecture/render-contract.md` section 2). It works without Bastion: everything below is
plain Docker Compose.

| File | Purpose |
|---|---|
| `compose.yaml` | Static base file. Services `edge`, `postgres`, `foundry`, `nexus` plus one-shot helpers `edge-init` and `postgres-init`. Profiles `edge`, `postgres`, `foundry`, `nexus`. |
| `compose.http3.yaml` | Overlay: publishes UDP on the HTTPS port and forces `FERRUM_ENABLE_HTTP3=true`. |
| `compose.production.yaml` | Overlay: TLS-terminating nginx + oauth2-proxy in front of Foundry (trusted-proxy auth) and Nexus; removes their host ports. |
| `config/resources.yaml` | Default (empty, valid) file-mode resources document. |
| `config/postgres/nexus-init.sql` | Idempotent Nexus role/database bootstrap run by `postgres-init`. |
| `config/nginx/` | nginx templates for the production overlay (edit `server_name` and the group policy). |

Requirements: Docker Engine 25+ (health check `start_interval`) with the Compose v2 plugin 2.24+
(`env_file.required`, `!reset`/`!override` in the production overlay), `openssl`. Linux x86_64 or arm64 hosts (all images are
multi-arch). Run every command from this directory: relative paths in `COMPOSE_FILE` and in
`FERRUM_EDGE_CONFIG_FILE` defaults resolve against it.

## Quick start without Bastion

```bash
cd containers/compose
SECRETS=/etc/ferrum-bastion/demo/dev          # any absolute path OUTSIDE the rendered/ tree
sudo install -d -m 0700 -o "$(id -u)" -g "$(id -g)" "$SECRETS"
umask 077

ADMIN_JWT="$(openssl rand -hex 32)"           # shared by Edge, Foundry and Nexus (three names)
PG_PASSWORD="$(openssl rand -hex 24)"
NEXUS_DB_PASSWORD="$(openssl rand -hex 24)"

cat > "$SECRETS/edge.env" <<EOF
FERRUM_ADMIN_JWT_SECRET=$ADMIN_JWT
FERRUM_BASIC_AUTH_HMAC_SECRET=$(openssl rand -hex 32)
FERRUM_METRICS_BEARER_TOKEN=$(openssl rand -hex 32)
# database mode only:
FERRUM_DB_URL=postgres://ferrum:$PG_PASSWORD@postgres:5432/ferrum?sslmode=disable
# Optional admin restrictions (unset: writable, no audience). Set the same audience as
# FERRUM_JWT_AUDIENCE in foundry.env and FERRUM_ADMIN_JWT_AUDIENCE in nexus.env, or their
# admin tokens are refused:
# FERRUM_ADMIN_READ_ONLY=true
# FERRUM_ADMIN_JWT_AUDIENCE=ferrum-admin
EOF

cat > "$SECRETS/postgres.env" <<EOF
POSTGRES_USER=ferrum
POSTGRES_PASSWORD=$PG_PASSWORD
POSTGRES_DB=ferrum
NEXUS_DB_NAME=nexus
NEXUS_DB_PASSWORD=$NEXUS_DB_PASSWORD
EOF

cat > "$SECRETS/foundry.env" <<EOF
FERRUM_JWT_SECRET=$ADMIN_JWT
FERRUM_BFF_AUTH_TOKEN=$(openssl rand -hex 32)
EOF

cat > "$SECRETS/nexus.env" <<EOF
NEXUS_SECRET_KEY=$(openssl rand -hex 32)
FERRUM_ADMIN_JWT_SECRET=$ADMIN_JWT
NEXUS_BOOTSTRAP_TOKEN=$(openssl rand -hex 32)
# FERRUM_NEXUS_DB_DRIVER=postgres only:
NEXUS_DB_URL=postgres://nexus:$NEXUS_DB_PASSWORD@postgres:5432/nexus
# Optional mail relay (unset: no relay; Nexus defaults port 587, secure false):
# NEXUS_SMTP_HOST=mail.example.com
# NEXUS_SMTP_PORT=587
# NEXUS_SMTP_SECURE=false
# NEXUS_SMTP_USER=mailer
# NEXUS_SMTP_PASSWORD=...
# NEXUS_EMAIL_FROM=portal@example.com
EOF
unset ADMIN_JWT PG_PASSWORD NEXUS_DB_PASSWORD

# The pins of the current suite release, read from ../../catalog.
. ../../tests/lib/suite-pins.sh
NEXUS_COMMIT=$(suite_commit ../.. nexus)
NEXUS_IMAGE=ferrum-bastion/nexus:$(suite_version ../.. nexus)-${NEXUS_COMMIT:0:7}

cat > bastion.env <<EOF
BASTION_ENVIRONMENT=dev
BASTION_SECRETS_DIR=$SECRETS
BASTION_STACK=demo
COMPOSE_PROFILES=edge,postgres,foundry,nexus
COMPOSE_PROJECT_NAME=demo_dev
FERRUM_EDGE_IMAGE=docker.io/ferrumedge/ferrum-edge@$(suite_image_digest ../.. edge)
FERRUM_EDGE_MODE=database
FERRUM_FOUNDRY_IMAGE=docker.io/ferrumedge/ferrum-foundry@$(suite_image_digest ../.. foundry)
FERRUM_NEXUS_DB_DRIVER=postgres
FERRUM_NEXUS_IMAGE=$NEXUS_IMAGE
EOF

# Nexus publishes no image: build it from the exact release commit (prints the local image id).
../../scripts/build-nexus-image.sh --commit "$NEXUS_COMMIT" --tag "$NEXUS_IMAGE"

docker compose --env-file bastion.env up -d --wait
docker compose --env-file bastion.env ps
```

Then: Edge proxy `http://127.0.0.1:8000`, Edge admin `http://127.0.0.1:9000` (loopback only),
Foundry `http://127.0.0.1:3000` (sign in with `FERRUM_BFF_AUTH_TOKEN`), Nexus `http://127.0.0.1:8787`
(register the first user with `NEXUS_BOOTSTRAP_TOKEN` to become super_admin).

Edge only, file mode: `COMPOSE_PROFILES=edge`, `FERRUM_EDGE_MODE=file`,
`FERRUM_EDGE_CONFIG_FILE=/abs/path/resources.yaml`, and only `edge.env` (without `FERRUM_DB_URL`).
Always take the digests from the catalog, as above, or from your `ferrum-stack.lock`.

Secret files are read by the Compose CLI on the host (mode 0600 is fine). Foundry and Nexus have no
`_FILE` secret indirection, so these values reach the containers as environment variables. Edge
accepts `<NAME>_VAULT`, `_AWS`, `_AZURE`, `_GCP` instead of a literal value in `edge.env`
(ferrum-edge `docs/configuration.md:8-9`), so that file holds a reference instead of the value.

## `bastion.env` variables

| Variable | Meaning | Default |
|---|---|---|
| `COMPOSE_PROJECT_NAME` | the CLI sets `<stack>_<environment>` (or `compose.projectName`) | required |
| `COMPOSE_PROFILES` | comma list of `edge`, `postgres`, `foundry`, `nexus` | `edge` (Compose itself has no default: set it) |
| `COMPOSE_FILE` | optional overlays, e.g. `compose.yaml:compose.http3.yaml` | `compose.yaml` |
| `BASTION_SECRETS_DIR` | absolute directory holding `edge.env`, `postgres.env`, `foundry.env`, `nexus.env` | required |
| `BASTION_STACK`, `BASTION_ENVIRONMENT`, `BASTION_TARGET` | values of the `com.ferrumedge.bastion.*` labels (`BASTION_TARGET` optional for standalone use) | required (`BASTION_TARGET` empty) |
| `BASTION_BIND_ADDRESS` | host address for published ports (not the Edge admin port, see below) | `127.0.0.1` |
| `BASTION_NETWORK_SUBNET` | subnet of the private network; also added to the Edge admin allowlist. Docker refuses two networks with overlapping pools, so every project on one Docker host needs its own subnet. The CLI writes `compose.networkSubnet`, or `10.231.<n>.0/24` with `n` derived from the project name | `10.231.0.0/24` |
| `FERRUM_EDGE_IMAGE` | Edge image, `repo@sha256:...` | required |
| `FERRUM_EDGE_MODE` | `file` or `database` (PostgreSQL) | `file` |
| `FERRUM_EDGE_NAMESPACE` | Edge `FERRUM_NAMESPACE`; also Nexus `FERRUM_NAMESPACE` and Foundry static grants | `ferrum` |
| `FERRUM_EDGE_LOG_LEVEL` | Edge `FERRUM_LOG_LEVEL` | `warn` |
| `FERRUM_EDGE_HTTP_PORT` / `FERRUM_EDGE_HTTPS_PORT` | Edge proxy ports, published N:N (the same number on the host and in the container) | `8000` / `8443` |
| `FERRUM_EDGE_ADMIN_PORT` | published host port of the admin API (loopback only; container port 9000) | `9000` |
| `FERRUM_EDGE_ENABLE_HTTP3` | Edge `FERRUM_ENABLE_HTTP3`; UDP is published only by `compose.http3.yaml` | `false` |
| `FERRUM_EDGE_BACKEND_ALLOW_IPS` | Edge `FERRUM_BACKEND_ALLOW_IPS` backend egress mode: `both`, `private` or `public` (ferrum-edge v1.0.1 `docs/configuration.md:1084`) | `both`; `public` with `compose.production.yaml` |
| `FERRUM_EDGE_CONFIG_FILE` | host path of the file-mode resources document | `./config/resources.yaml` |
| `FERRUM_FOUNDRY_IMAGE` / `FERRUM_FOUNDRY_PORT` | Foundry image (digest) and host port | none / `3000` |
| `FERRUM_NEXUS_IMAGE` / `FERRUM_NEXUS_PORT` / `FERRUM_NEXUS_PUBLIC_URL` | Nexus image, host port, public origin (`NEXUS_PUBLIC_URL`) | none / `8787` / `http://127.0.0.1:8787` |
| `FERRUM_NEXUS_DB_DRIVER` | `sqlite` (volume `nexus-data`) or `postgres` (`NEXUS_DB_URL` in `nexus.env`) | `sqlite` |
| `FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS` | Nexus `NEXUS_ALLOW_PRIVATE_UPSTREAMS` (ferrum-nexus v1.0.0 `server/src/config/index.ts:703`, Nexus default `false`). With `false`, Nexus publishes only while Edge allows public backends only (`FERRUM_EDGE_BACKEND_ALLOW_IPS=public`) | `true` (evaluation); `false` with `compose.production.yaml` |
| `POSTGRES_IMAGE` | digest-pinned PostgreSQL image (also used by the one-shot helpers) | the pin written in `compose.yaml` |

Product settings this bundle fixes, with their upstream source, are commented inline in
`compose.yaml`. Notable ones:

- Edge admin binds `0.0.0.0` inside the container with `FERRUM_ADMIN_ALLOWED_CIDRS=127.0.0.1/32,::1/128,<subnet>`.
  The allowlist must contain loopback, otherwise the image health probe is refused (Edge v1.0.1
  checks the allowlist at accept time with no loopback exemption). The CLI refuses
  `products.edge.admin.allowedCidrs` on Compose targets (BST-3110) for that reason.
- The admin port is published on `127.0.0.1` only, whatever `BASTION_BIND_ADDRESS` says: plaintext
  admin must not leave the host.
- Edge listens on the port numbers it is published on: `FERRUM_PROXY_HTTP_PORT` /
  `FERRUM_PROXY_HTTPS_PORT` follow `FERRUM_EDGE_HTTP_PORT` / `FERRUM_EDGE_HTTPS_PORT` and the
  mappings are `N:N`. Edge advertises HTTP/3 as `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"`, so a
  container port different from the host port would point clients at the wrong UDP port. Ports
  below 1024 (for example `80`/`443`) work for the non-root image with all capabilities dropped,
  because Docker sets `net.ipv4.ip_unprivileged_port_start=0` in container network namespaces
  (verified on Docker 29.5.2). An engine that does not do this (check with
  `docker run --rm <image> sysctl net.ipv4.ip_unprivileged_port_start`) needs ports of 1024 or above.
- Foundry (base file) runs `FERRUM_AUTH_MODE=static` with `FERRUM_ALLOW_INSECURE_STATIC_AUTH=true`,
  `FERRUM_ALLOW_INSECURE_ADMIN_HTTP=true`, `FERRUM_SECURE_COOKIES=false` and
  `FERRUM_JWT_NAMESPACES=<namespace>`. **Evaluation only** (label
  `com.ferrumedge.bastion.evaluation-only=true`).
- Nexus (base file) runs `NEXUS_COOKIE_SECURE=false`, `FERRUM_ADMIN_ALLOW_INSECURE_HTTP=true` and,
  unless `FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS` says otherwise, `NEXUS_ALLOW_PRIVATE_UPSTREAMS=true`.
  **Evaluation only.** Exactly one Nexus instance: never scale it.

## Security posture

Every long-running service: read-only root filesystem with `tmpfs` scratch space,
`no-new-privileges`, `cap_drop: [ALL]`, `restart: unless-stopped`, health checks
(Edge `ferrum-edge health`, Foundry `/api/health/ready`, Nexus `/api/health`, PostgreSQL `pg_isready`).
Edge state (`managed-tls`, admin audit spool/fallback) lives on the `edge-state` volume, chowned to
UID 65532 by `edge-init` (the only service with `CHOWN`/`FOWNER`, no network). PostgreSQL runs as
UID 70 and is not published. All resources carry `com.ferrumedge.bastion.stack`,
`com.ferrumedge.bastion.environment`, `com.ferrumedge.bastion.ownership=managed`, and
`com.ferrumedge.bastion.target`.

## HTTP/3

Compose cannot publish a port conditionally, so UDP lives in an overlay. Set both:

```bash
FERRUM_EDGE_ENABLE_HTTP3=true
COMPOSE_FILE=compose.yaml:compose.http3.yaml
```

The QUIC listener also needs frontend TLS. Without extra mounts, put the certificate and key in
`edge.env` as `FERRUM_FRONTEND_TLS_CERT_SOURCE` / `FERRUM_FRONTEND_TLS_KEY_SOURCE` (a double-quoted
multi-line PEM value, or a `vault://` / `aws://` / `azure://` / `gcp://` reference). UDP on the HTTPS
port must be open end to end.

The overlay publishes UDP `FERRUM_EDGE_HTTPS_PORT:FERRUM_EDGE_HTTPS_PORT`, the port Edge advertises in
`Alt-Svc` (for example `FERRUM_EDGE_HTTPS_PORT=443` gives `Alt-Svc: h3=":443"` and `443/udp`). Anything
in front of the host that rewrites the port (NAT, a load balancer listening elsewhere) breaks the
upgrade: clients then dial the advertised port.

## Production overlay (single host)

```bash
COMPOSE_FILE=compose.yaml:compose.production.yaml   # in bastion.env; BASTION_BIND_ADDRESS=0.0.0.0
```

Adds `proxy` (nginx, the only service on `:443`; keep `FERRUM_EDGE_HTTPS_PORT` off `443` on the same
bind address, or Docker refuses the second publish) and `oauth2-proxy` (OIDC). Foundry switches to
`trusted-proxy` auth with Secure cookies and HSTS; Foundry and Nexus lose their host ports; Nexus
gets Secure cookies, `NEXUS_TRUSTED_PROXIES=<subnet>` and `NEXUS_ALLOW_PRIVATE_UPSTREAMS=false`,
and Edge gets `FERRUM_BACKEND_ALLOW_IPS=public` (Nexus's public-only guarantee). Both are defaults:
explicit `FERRUM_EDGE_BACKEND_ALLOW_IPS` / `FERRUM_NEXUS_ALLOW_PRIVATE_UPSTREAMS` in `bastion.env`
win; read the comment in the overlay if Edge must reach private backends. Additional files in `BASTION_SECRETS_DIR`:

```bash
TPS="$(openssl rand -hex 32)"
printf 'FERRUM_TRUSTED_PROXY_SECRET=%s\n' "$TPS" >> "$SECRETS/foundry.env"   # and remove FERRUM_BFF_AUTH_TOKEN
install -d -m 0700 "$SECRETS/nginx" "$SECRETS/tls"
printf 'set $ferrum_proxy_secret "%s";\n' "$TPS" > "$SECRETS/nginx/ferrum-proxy-secret.conf"
unset TPS
# $SECRETS/tls/{foundry,portal}.{crt,key}: certificates for the two server_name values
# $SECRETS/oauth2-proxy.env: see ferrum-foundry deploy/starter/oauth2-proxy.env.example
#   (OAUTH2_PROXY_COOKIE_SECRET: openssl rand -base64 32 | tr -- '+/' '-_')
```

Edit `config/nginx/bastion.conf` (`server_name`; the portal name must match
`FERRUM_NEXUS_PUBLIC_URL`) and `config/nginx/identity/policy.conf` (groups → role/namespaces).

Sign-out ends the oauth2-proxy session only. The identity provider's own session stays, so the next
sign-in can succeed without a password. Where browsers are shared, set
`OAUTH2_PROXY_BACKEND_LOGOUT_URL` in `oauth2-proxy.env` if your provider's logout endpoint accepts a
server-side call with the ID token, and test it (ferrum-foundry@v1.4.0 `docs/deployment.md`).

Sessions: oauth2-proxy refreshes a session with the identity provider once it is a minute old
(`--cookie-refresh=1m`) and ends it when the provider refuses, so a user disabled there or removed
from `ferrum-admins` / `ferrum-operators` / `ferrum-viewers` loses Foundry access about a minute
later; nginx passes the re-issued cookie to the browser. The cookie lapses 8 hours after the last
refresh (`--cookie-expire=8h`). The refresh needs a refresh token: some providers issue one only
for an `offline_access` scope or a client setting. Without one, oauth2-proxy re-verifies the
stored ID token instead and the session ends when that token expires, so revocation takes up to
the ID token lifetime. Limits of
cookie sessions (oauth2-proxy v7.15.6): a group change reaches Foundry at a refresh only when the
provider returns a new ID token with it (Keycloak, Microsoft Entra ID, Okta, Auth0 and Google do
for the `openid` scope); otherwise the session keeps the groups it started with until the provider
refuses the refresh, so remove access by disabling the user. A refresh extends the session, so its
longest life is the provider's refresh-token or SSO-session maximum. With strict single-use
refresh-token rotation and no reuse grace period, two requests that refresh at the same moment can
end the session (the user signs in again); allow a short reuse interval at the provider. A session
that grows past 4 kB at a refresh, and so changes from one cookie to several, can also end that
way. nginx passes up to four session cookies and accepts request headers up
to 32 kB; it reads `config/nginx/` only at start, so after updating the bundle recreate it
(`docker compose --env-file bastion.env up -d --force-recreate proxy`). `tests/integration/foundry-oidc/run.sh compose-session-revoked` checks this with the
overlay's nginx and oauth2-proxy.

## Operations

- Status: `docker compose --env-file bastion.env ps`; logs: `... logs -f edge`.
- File mode, new resources document: validate it first
  (`docker run --rm -v /abs/new.yaml:/r.yaml:ro <FERRUM_EDGE_IMAGE> validate --mode file --spec /r.yaml`),
  replace the file atomically, then `docker compose --env-file bastion.env restart edge`. A single-file
  bind mount pins the old inode after an atomic rename, so `docker compose kill -s HUP edge` only sees
  in-place edits, which upstream warns against. The file must be readable by UID 65532 (0644 on
  Docker Desktop/colima shares; Edge logs a world-readable warning).
- Upgrade: see [below](#upgrade).
- Remove: `docker compose --env-file bastion.env down` keeps volumes; `down -v` deletes all data.

## Upgrade

Edge in database mode migrates its database when the new version starts, Nexus only with its migrate command. An older
Edge or Nexus refuses a migrated database, so the backup is the only way back.

Go one suite at a time, as the CLI does: nothing here stops a longer step, and the project has not tested one. From the
1.5.0 products, go to 1.6.0 first, with all steps below.

1. Stop Nexus: `docker compose --env-file bastion.env stop nexus`. Let nobody write through the Edge admin API until step 5
   is done: going back loses such writes.
2. Back up every database that is in use, all together, and keep the old `bastion.env` and the secrets directory. `<backup>`
   is the absolute path of a new directory. Run only the lines for your settings:

   | Setting | Database | Back up with |
   |---|---|---|
   | `FERRUM_EDGE_MODE=file` (default) | none | nothing; keep the resources document |
   | `FERRUM_EDGE_MODE=database` | PostgreSQL, `$POSTGRES_DB` | the first `pg_dump` |
   | `FERRUM_NEXUS_DB_DRIVER=sqlite` (default) | SQLite in the volume `nexus-data` | `cp`, with Nexus stopped |
   | `FERRUM_NEXUS_DB_DRIVER=postgres` | PostgreSQL, `$NEXUS_DB_NAME` | the second `pg_dump` |
   | a URL to a server of your own | there | that server's own tools |

   ```bash
   mkdir -m 700 <backup>
   docker compose --env-file bastion.env exec -T postgres sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$POSTGRES_DB"' > <backup>/edge.dump
   docker compose --env-file bastion.env cp nexus:/app/data <backup>/nexus-data
   docker compose --env-file bastion.env exec -T postgres sh -c 'exec pg_dump -U "$POSTGRES_USER" --format=custom "$NEXUS_DB_NAME"' > <backup>/nexus.dump
   ```

   A failed `pg_dump` leaves an empty file behind: check every exit status.
3. Change the image digests in `bastion.env` and run `docker compose --env-file bastion.env up -d --wait edge`.
4. If the new Nexus release has schema migrations (1.5.0 and 1.6.0 do, 1.7.0 has none of its own), run `docker compose
   --env-file bastion.env run --rm --no-deps nexus node server/dist/db/migrate-cli.js` (ferrum-nexus
   `docs/operations.md`).
5. `docker compose --env-file bastion.env up -d --wait`.

The [upgrade guide](../../docs/guides/upgrading.md) has the checks for each step and the way back.

## What is verified

`tests/e2e/compose/run.sh` (results in `tests/e2e/compose/RESULTS.md`) runs on real containers:
file mode proxying to a backend, database mode with PostgreSQL (admin write + proxied request), the
full suite (Foundry ready, Nexus healthy and reaching Edge), idempotent re-`up`, clean `down -v`,
and the HTTP/3 overlay on a non-default port (18443 published N:N for TCP and UDP, QUIC listener
started, `Alt-Svc: h3=":18443"` on a proxied HTTPS response). An actual HTTP/3 request over UDP was
not made (no HTTP/3-capable client in the test environment). Binding ports 80/443 as UID 65532
with all capabilities dropped was checked by hand on Docker 29.5.2. The production overlay passed
`docker compose config` and `nginx -t`, and a manual run (2026-12-06) showed Nexus served through
nginx/TLS and Foundry healthy in trusted-proxy mode; that run did **not** exercise the OIDC login path.
`make test-foundry-oidc` signs in through the overlay's nginx and oauth2-proxy, with a test OIDC
provider and a stand-in for Foundry.

## Limitations

- PostgreSQL here is evaluation-grade (single container, no backups, no TLS). Use a managed database
  by pointing `FERRUM_DB_URL` / `NEXUS_DB_URL` elsewhere and dropping the `postgres` profile.
- Database mode in this bundle is PostgreSQL only (`FERRUM_DB_TYPE=postgres`).
- Edge admin traffic from Foundry/Nexus is plaintext on the private bridge network, also with the
  production overlay (no admin TLS material in the render contract).
- No CP/DP topology on Compose; use the VM (Ansible) or Kubernetes targets.
- The production overlay publishes nginx on port 443 and has no port variable.
- Compose resource limits are not set; size the host per ferrum-edge `docs/infrastructure_sizing.md`.
