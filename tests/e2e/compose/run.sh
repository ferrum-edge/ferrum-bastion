#!/usr/bin/env bash
# Real end-to-end test of the Compose bundle (containers/compose) WITHOUT the Bastion CLI.
#
# Everything a customer would write by hand is generated here: secret env files (openssl rand,
# mode 0600) and bastion.env. Scenarios, each on real containers:
#   1. edge file mode + sample resources.yaml proxying to a tiny backend container
#   2. edge database mode + bundled postgres (admin API write, proxied request, migrations table),
#      then the admin restrictions read-only mode and JWT audience set in edge.env
#   3. full local suite: edge (database) + postgres + foundry + nexus (postgres driver)
#   4. idempotency: a second `up -d --wait` on scenario 3 recreates nothing
#   5. teardown: `down -v` leaves no containers, networks or volumes of the project
#   6. HTTP/3 overlay selected with COMPOSE_FILE on a non-default port (18443): tcp+udp
#      published N:N, QUIC listener started, Alt-Svc advertises the published port
# Wall-clock timings are written to tests/e2e/compose/RESULTS.md (real measurements).
#
# Requirements: docker (Compose v2 plugin or docker-compose), openssl, curl, python3 (JWT minting).
# Environment:
#   BASTION_E2E_TMPDIR   parent of the temporary work dir; must be shared with the Docker VM
#                        (Docker Desktop/colima file sharing). Default: tests/e2e/compose/.work
#                        (git-ignored; inside the repository, so shared whenever the checkout is).
#   Evidence for CI (summary + redacted `compose ps`/logs per scenario) is written to
#   tests/e2e/compose/.work/evidence/ (override with BASTION_E2E_EVIDENCE_DIR).
#   BASTION_E2E_NEXUS_IMAGE  Nexus image to use (default ferrum-bastion/nexus:1.0.0-40e21d0; built
#                        with scripts/build-nexus-image.sh when absent).
#   BASTION_E2E_RESULTS  results file (default tests/e2e/compose/RESULTS.md; "-" disables).
#   BASTION_E2E_KEEP=1   keep the work directory (secrets are throwaway test values).
# Single quotes are deliberate: backticks are Markdown, and $VARS expand inside the containers.
# shellcheck disable=SC2016
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../../.." && pwd)"
bundle="$repo_root/containers/compose"
backend_fixture="$here/backend.compose.yaml"
results_file="${BASTION_E2E_RESULTS:-$here/RESULTS.md}"

log() { printf '[e2e-compose] %s\n' "$*" >&2; }
fail() { log "FAIL: $*"; exit 1; }

for tool in docker openssl curl python3; do
  command -v "$tool" >/dev/null 2>&1 || fail "$tool is required"
done

if docker compose version >/dev/null 2>&1; then
  compose_cmd=(docker compose)
elif command -v docker-compose >/dev/null 2>&1; then
  compose_cmd=(docker-compose)
else
  fail "Docker Compose v2 is required (docker compose or docker-compose)"
fi
compose_version="$("${compose_cmd[@]}" version --short 2>/dev/null || echo unknown)"

now() {
  if [ -n "${EPOCHREALTIME:-}" ]; then printf '%s' "${EPOCHREALTIME/,/.}"; else date +%s; fi
}
elapsed() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.1f", b - a }'; }

# ---- images (from the catalog; override with env) ----------------------------------------------
catalog_default_digest() { # <product yaml>: digest of the first `variant: default` image
  awk '/- variant: default/ { f = 1 } f && /digest:/ { print $2; exit }' "$1"
}
edge_digest="$(catalog_default_digest "$repo_root/catalog/products/edge.yaml")"
foundry_digest="$(catalog_default_digest "$repo_root/catalog/products/foundry.yaml")"
postgres_ref="$(awk '/- id: postgres/ { f = 1 } f && /reference:/ { print $2; exit }' "$repo_root/catalog/dependencies.yaml")"
[[ "$edge_digest" =~ ^sha256:[0-9a-f]{64}$ ]] || fail "could not read the Edge digest from the catalog"
[[ "$foundry_digest" =~ ^sha256:[0-9a-f]{64}$ ]] || fail "could not read the Foundry digest from the catalog"
[[ "$postgres_ref" == *@sha256:* ]] || fail "could not read the postgres reference from the catalog"
edge_image="${FERRUM_EDGE_IMAGE:-docker.io/ferrumedge/ferrum-edge@$edge_digest}"
foundry_image="${FERRUM_FOUNDRY_IMAGE:-docker.io/ferrumedge/ferrum-foundry@$foundry_digest}"
postgres_image="${POSTGRES_IMAGE:-$postgres_ref}"
nexus_image="${BASTION_E2E_NEXUS_IMAGE:-ferrum-bastion/nexus:1.0.0-40e21d0}"
backend_image="$(awk '/image:/ { print $2; exit }' "$backend_fixture")"

image_present() { docker image inspect "$1" >/dev/null 2>&1 && echo yes || echo no; }
pre_edge="$(image_present "$edge_image")"
pre_foundry="$(image_present "$foundry_image")"
pre_postgres="$(image_present "$postgres_image")"
pre_backend="$(image_present "$backend_image")"
pre_nexus="$(image_present "$nexus_image")"
if [ "$pre_nexus" = no ]; then
  [ -z "${BASTION_E2E_NEXUS_IMAGE:-}" ] || fail "BASTION_E2E_NEXUS_IMAGE=$nexus_image is not present locally"
  log "building $nexus_image with scripts/build-nexus-image.sh"
  nexus_commit="$(awk '/^ *commit:/ { print $2; exit }' "$repo_root/catalog/products/nexus.yaml")"
  "$repo_root/scripts/build-nexus-image.sh" --commit "$nexus_commit" --tag "$nexus_image" >/dev/null
fi
nexus_image_id="$(docker image inspect --format '{{.Id}}' "$nexus_image")"

# ---- work dir, ports, cleanup -----------------------------------------------------------------
work_parent="${BASTION_E2E_TMPDIR:-$here/.work}"
mkdir -p "$work_parent"
work="$(mktemp -d "$work_parent/bastion-compose-e2e.XXXXXX")"
evidence="${BASTION_E2E_EVIDENCE_DIR:-$here/.work/evidence}"
mkdir -p "$evidence"
# Fresh evidence per run: only this script's own files are removed.
find "$evidence" -maxdepth 1 -type f \( -name '*.log' -o -name '*.md' \) -exec rm -f {} +
http_port="${BASTION_E2E_HTTP_PORT:-28000}"
https_port="${BASTION_E2E_HTTPS_PORT:-28443}"
h3_port="${BASTION_E2E_H3_PORT:-18443}"
admin_port="${BASTION_E2E_ADMIN_PORT:-29000}"
foundry_port="${BASTION_E2E_FOUNDRY_PORT:-23000}"
nexus_port="${BASTION_E2E_NEXUS_PORT:-28787}"
run_id="$(openssl rand -hex 3)"
stack="e2e${run_id}"
projects=()
declare -a result_rows=()
overall="FAIL"

compose_p() { # <scenario dir> <extra -f files...> -- <compose args...>
  local dir="$1"; shift
  local files=(-f "$bundle/compose.yaml")
  while [ "$#" -gt 0 ] && [ "$1" != "--" ]; do files+=(-f "$1"); shift; done
  shift
  "${compose_cmd[@]}" --project-directory "$bundle" "${files[@]}" --env-file "$dir/bastion.env" "$@"
}

cleanup() {
  local rc=$?
  for p in "${projects[@]:-}"; do
    [ -n "$p" ] || continue
    if [ "$overall" != PASS ]; then
      docker ps -a --filter "label=com.docker.compose.project=$p" --format '{{.Names}}' | while read -r name; do
        docker logs --timestamps "$name" 2>&1 | redact > "$evidence/failure-$name.log" || true
      done
    fi
    docker ps -aq --filter "label=com.docker.compose.project=$p" | while read -r id; do docker rm -f "$id" >/dev/null 2>&1 || true; done
    docker network ls -q --filter "label=com.docker.compose.project=$p" | while read -r id; do docker network rm "$id" >/dev/null 2>&1 || true; done
    docker volume ls -q --filter "label=com.docker.compose.project=$p" | while read -r id; do docker volume rm "$id" >/dev/null 2>&1 || true; done
  done
  if [ "${BASTION_E2E_KEEP:-0}" = 1 ]; then
    log "kept work dir $work"
  else
    case "$work" in
      "$work_parent"/bastion-compose-e2e.?*) rm -rf -- "$work" ;;
      *) log "not removing unexpected work dir $work" ;;
    esac
  fi
  write_results
  exit "$rc"
}

write_results() {
  [ "$results_file" != "-" ] || return 0
  local docker_server docker_os cpus mem
  docker_server="$(docker version --format '{{.Server.Version}}' 2>/dev/null || echo unknown)"
  docker_os="$(docker version --format '{{.Server.Os}}/{{.Server.Arch}}' 2>/dev/null || echo unknown)"
  cpus="$(docker info --format '{{.NCPU}}' 2>/dev/null || echo ?)"
  mem="$(docker info --format '{{.MemTotal}}' 2>/dev/null | awk '{ printf "%.1f GiB", $1 / 1073741824 }')"
  {
    printf '# Compose end-to-end results\n\n'
    printf 'Written by `tests/e2e/compose/run.sh` on every run (real measurements; never edited by hand).\n'
    printf 'Timings are wall clock for the whole scenario, including container start, health waits and assertions.\n\n'
    printf '| Field | Value |\n|---|---|\n'
    printf '| Date (UTC) | %s |\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf '| Overall | %s |\n' "$overall"
    printf '| Host | %s; Docker server %s, %s CPUs, %s |\n' "$(uname -srm)" "$docker_os" "$cpus" "$mem"
    printf '| Docker | %s |\n' "$docker_server"
    printf '| Compose | %s (`%s`) |\n' "$compose_version" "${compose_cmd[*]}"
    printf '| Edge image | `%s` (present before run: %s) |\n' "$edge_image" "$pre_edge"
    printf '| Foundry image | `%s` (present before run: %s) |\n' "$foundry_image" "$pre_foundry"
    printf '| Nexus image | `%s` id `%s` (present before run: %s) |\n' "$nexus_image" "$nexus_image_id" "$pre_nexus"
    printf '| PostgreSQL image | `%s` (present before run: %s) |\n' "$postgres_image" "$pre_postgres"
    printf '| Test backend image | `%s` (present before run: %s) |\n\n' "$backend_image" "$pre_backend"
    printf '| # | Scenario | Result | Wall clock (s) | Checks |\n|---|---|---|---|---|\n'
    local row
    for row in "${result_rows[@]}"; do printf '%s\n' "$row"; done
  } > "$results_file"
  log "results written to $results_file"
  cp "$results_file" "$evidence/RESULTS.md" 2>/dev/null || true
}
trap cleanup EXIT

record() { # <n> <name> <result> <seconds> <checks>
  result_rows+=("| $1 | $2 | $3 | $4 | $5 |")
}

# ---- preflight: is the work dir visible to the Docker engine? ---------------------------------
probe_value="$(openssl rand -hex 8)"
printf '%s' "$probe_value" > "$work/probe"
seen="$(docker run --rm --network none -v "$work/probe:/probe:ro" --entrypoint cat "$postgres_image" /probe 2>/dev/null || true)"
[ "$seen" = "$probe_value" ] || fail "the Docker engine cannot see $work; set BASTION_E2E_TMPDIR to a directory shared with the Docker VM"

# ---- helpers -------------------------------------------------------------------------------------

redact() { # stdin -> stdout with every value from the generated secret files replaced
  python3 -I -c '
import glob, sys
values = set()
for path in glob.glob(sys.argv[1] + "/*/secrets/*.env"):
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            line = line.rstrip("\n")
            head, sep, value = line.partition("=")
            if sep and head.replace("_", "").isalnum() and head.isupper():
                value = value.strip(chr(34))
                if len(value) >= 8:
                    values.add(value)
            elif len(line.strip(chr(34) + " ")) >= 16:  # continuation line of a multi-line (PEM) value
                values.add(line.strip(chr(34) + " "))
data = sys.stdin.read()
for value in sorted(values, key=len, reverse=True):
    data = data.replace(value, "[REDACTED]")
sys.stdout.write(data)
' "$work"
}

capture_evidence() { # <scenario dir> <project> <label> [extra -f files...]
  local dir="$1" project="$2" label="$3"; shift 3
  local files=()
  local f
  for f in "$@"; do files+=("$f"); done
  {
    printf '## %s (project %s)\n\n```\n' "$label" "$project"
    compose_p "$dir" "${files[@]}" -- ps -a --format 'table {{.Service}}\t{{.State}}\t{{.Health}}\t{{.Image}}' 2>&1 || true
    printf '```\n\n'
  } | redact >> "$evidence/summary.md"
  compose_p "$dir" "${files[@]}" -- logs --no-color --timestamps 2>&1 | redact > "$evidence/$label.log" || true
}
rand_hex() { openssl rand -hex "$1"; }

write_secret_file() { # <path> then KEY=VALUE lines on stdin
  ( umask 077; cat > "$1" )
}

new_scenario() { # <name> -> prints the scenario dir; creates secrets dir
  local dir="$work/$1"
  mkdir -p "$dir/secrets"
  chmod 0700 "$dir/secrets"
  printf '%s' "$dir"
}

write_bastion_env() { # <dir> <project> <profiles> <mode> [extra KEY=VALUE...]
  local dir="$1" project="$2" profiles="$3" mode="$4"; shift 4
  {
    printf 'BASTION_BIND_ADDRESS=127.0.0.1\n'
    printf 'BASTION_ENVIRONMENT=e2e\n'
    printf 'BASTION_NETWORK_SUBNET=10.231.0.0/24\n'
    printf 'BASTION_SECRETS_DIR=%s\n' "$dir/secrets"
    printf 'BASTION_STACK=%s\n' "$stack"
    printf 'COMPOSE_PROFILES=%s\n' "$profiles"
    printf 'COMPOSE_PROJECT_NAME=%s\n' "$project"
    printf 'FERRUM_EDGE_ADMIN_PORT=%s\n' "$admin_port"
    printf 'FERRUM_EDGE_ENABLE_HTTP3=false\n'
    printf 'FERRUM_EDGE_HTTPS_PORT=%s\n' "$https_port"
    printf 'FERRUM_EDGE_HTTP_PORT=%s\n' "$http_port"
    printf 'FERRUM_EDGE_IMAGE=%s\n' "$edge_image"
    printf 'FERRUM_EDGE_LOG_LEVEL=info\n'
    printf 'FERRUM_EDGE_MODE=%s\n' "$mode"
    printf 'FERRUM_EDGE_NAMESPACE=ferrum\n'
    printf 'FERRUM_FOUNDRY_IMAGE=%s\n' "$foundry_image"
    printf 'FERRUM_FOUNDRY_PORT=%s\n' "$foundry_port"
    printf 'FERRUM_NEXUS_IMAGE=%s\n' "$nexus_image"
    printf 'FERRUM_NEXUS_PORT=%s\n' "$nexus_port"
    printf 'FERRUM_NEXUS_PUBLIC_URL=http://127.0.0.1:%s\n' "$nexus_port"
    printf 'POSTGRES_IMAGE=%s\n' "$postgres_image"
    local kv
    for kv in "$@"; do printf '%s\n' "$kv"; done
  } | sort > "$dir/bastion.env"
  projects+=("$project")
}

http_status() { # <url> [curl args...] -> prints status, body in $work/last-body
  local url="$1"; shift
  curl -sS -o "$work/last-body" -w '%{http_code}' --max-time 10 "$@" "$url" || echo 000
}

expect_status() { # <expected> <url> [curl args...]
  local want="$1" url="$2"; shift 2
  local got
  got="$(http_status "$url" "$@")"
  [ "$got" = "$want" ] || { log "body: $(head -c 400 "$work/last-body" 2>/dev/null)"; fail "GET $url returned $got, expected $want"; }
}

mint_admin_jwt() { # <secret env file> [aud] -> HS256 admin JWT (claims per Edge docs/admin_api.md:85-91)
  python3 -I - "$1" "${2:-}" <<'PY'
import base64, hashlib, hmac, json, sys, time, uuid
secret = None
with open(sys.argv[1], encoding="utf-8") as fh:
    for line in fh:
        if line.startswith("FERRUM_ADMIN_JWT_SECRET="):
            secret = line.split("=", 1)[1].rstrip("\n")
if not secret:
    sys.exit("FERRUM_ADMIN_JWT_SECRET missing")
b64 = lambda raw: base64.urlsafe_b64encode(raw).rstrip(b"=").decode()
now = int(time.time())
header = b64(json.dumps({"alg": "HS256", "typ": "JWT"}, separators=(",", ":")).encode())
claims = {"iss": "ferrum-edge", "sub": "bastion-e2e", "iat": now, "nbf": now - 5, "exp": now + 300,
          "jti": str(uuid.uuid4()), "role": "admin"}
if len(sys.argv) > 2 and sys.argv[2]:
    claims["aud"] = sys.argv[2]
payload = b64(json.dumps(claims, separators=(",", ":")).encode())
signature = b64(hmac.new(secret.encode(), f"{header}.{payload}".encode(), hashlib.sha256).digest())
print(f"{header}.{payload}.{signature}")
PY
}

auth_header() { # <token> -> path of a 0600 curl header file, so the token stays out of argv
  ( umask 077; printf 'Authorization: Bearer %s\n' "$1" > "$work/auth-header" )
  printf '%s' "$work/auth-header"
}

assert_labels() { # <project> <service>
  local id
  id="$(docker ps -q --filter "label=com.docker.compose.project=$1" --filter "label=com.docker.compose.service=$2")"
  [ -n "$id" ] || fail "no running container for service $2"
  [ "$(docker inspect --format '{{index .Config.Labels "com.ferrumedge.bastion.stack"}}' "$id")" = "$stack" ] || fail "$2 lacks the stack label"
  [ "$(docker inspect --format '{{index .Config.Labels "com.ferrumedge.bastion.ownership"}}' "$id")" = managed ] || fail "$2 lacks the ownership label"
  [ "$(docker inspect --format '{{.HostConfig.ReadonlyRootfs}}' "$id")" = true ] || fail "$2 root filesystem is not read-only"
}

assert_gone() { # <project>
  local c n v
  c="$(docker ps -aq --filter "label=com.docker.compose.project=$1" | wc -l | tr -d ' ')"
  n="$(docker network ls -q --filter "label=com.docker.compose.project=$1" | wc -l | tr -d ' ')"
  v="$(docker volume ls -q --filter "label=com.docker.compose.project=$1" | wc -l | tr -d ' ')"
  [ "$c" = 0 ] && [ "$n" = 0 ] && [ "$v" = 0 ] || fail "project $1 left containers=$c networks=$n volumes=$v"
}

edge_secrets() { # <dir> [database url]
  {
    printf 'FERRUM_ADMIN_JWT_SECRET=%s\n' "$2"
    printf 'FERRUM_BASIC_AUTH_HMAC_SECRET=%s\n' "$(rand_hex 32)"
    printf 'FERRUM_METRICS_BEARER_TOKEN=%s\n' "$(rand_hex 32)"
    if [ -n "${3:-}" ]; then printf 'FERRUM_DB_URL=%s\n' "$3"; fi
  } | write_secret_file "$1/secrets/edge.env"
}

postgres_secrets() { # <dir> <postgres password> <nexus password>
  {
    printf 'NEXUS_DB_NAME=nexus\n'
    printf 'NEXUS_DB_PASSWORD=%s\n' "$3"
    printf 'POSTGRES_DB=ferrum\n'
    printf 'POSTGRES_PASSWORD=%s\n' "$2"
    printf 'POSTGRES_USER=ferrum\n'
  } | write_secret_file "$1/secrets/postgres.env"
}

# =================================================================================================
# Scenario 1: edge, file mode, proxying to a local backend container
# =================================================================================================
log "scenario 1: edge file mode"
s1="$(new_scenario file)"
cat > "$s1/resources.yaml" <<'EOF'
version: "1"
resource_counts:
  proxies: 1
  consumers: 0
  plugin_configs: 0
  upstreams: 0
proxies:
  - id: "e2e-backend"
    name: "Bastion e2e backend"
    listen_path: "/e2e"
    backend_scheme: http
    backend_host: "backend"
    backend_port: 8081
    strip_listen_path: true
consumers: []
plugin_configs: []
upstreams: []
EOF
# Read by UID 65532 inside the container through the bind mount.
chmod 0644 "$s1/resources.yaml"
edge_secrets "$s1" "$(rand_hex 32)"
p1="bastion-e2e-file-$run_id"
write_bastion_env "$s1" "$p1" edge file "FERRUM_EDGE_CONFIG_FILE=$s1/resources.yaml"
t0="$(now)"
compose_p "$s1" "$backend_fixture" -- up -d --wait --wait-timeout 180 >&2 || { compose_p "$s1" "$backend_fixture" -- logs --no-color edge >&2 || true; fail "scenario 1 up"; }
expect_status 200 "http://127.0.0.1:$admin_port/health"
grep -q '"ready"' "$work/last-body" || fail "/health body lacks readiness: $(cat "$work/last-body")"
expect_status 200 "http://127.0.0.1:$http_port/e2e/hello"
grep -q '"backend":"ok"' "$work/last-body" || fail "proxied body unexpected: $(cat "$work/last-body")"
compose_p "$s1" "$backend_fixture" -- exec -T edge /app/ferrum-edge health >/dev/null || fail "ferrum-edge health failed in the container"
assert_labels "$p1" edge
capture_evidence "$s1" "$p1" scenario-1-file "$backend_fixture"
compose_p "$s1" "$backend_fixture" -- down -v --remove-orphans >&2
assert_gone "$p1"
t1="$(now)"
record 1 "edge file mode + resources.yaml -> backend container" PASS "$(elapsed "$t0" "$t1")" \
  "up --wait; admin /health 200 ready; GET /e2e/hello via Edge 200 from backend; in-container health; labels + read-only rootfs; down -v clean"

# =================================================================================================
# Scenario 2: edge database mode + postgres
# =================================================================================================
log "scenario 2: edge database mode + postgres"
s2="$(new_scenario database)"
pg_pw="$(rand_hex 24)"
edge_secrets "$s2" "$(rand_hex 32)" "postgres://ferrum:$pg_pw@postgres:5432/ferrum?sslmode=disable"
postgres_secrets "$s2" "$pg_pw" "$(rand_hex 24)"
p2="bastion-e2e-db-$run_id"
write_bastion_env "$s2" "$p2" edge,postgres database
t0="$(now)"
compose_p "$s2" "$backend_fixture" -- up -d --wait --wait-timeout 240 >&2 || { compose_p "$s2" "$backend_fixture" -- logs --no-color edge postgres >&2 || true; fail "scenario 2 up"; }
expect_status 200 "http://127.0.0.1:$admin_port/health"
token="$(mint_admin_jwt "$s2/secrets/edge.env")"
code="$(http_status "http://127.0.0.1:$admin_port/proxies" -X POST -H "Authorization: Bearer $token" \
  -H 'Content-Type: application/json' -H 'X-Ferrum-Namespace: ferrum' \
  -d '{"id":"e2e-db-backend","listen_path":"/db-e2e","backend_scheme":"http","backend_host":"backend","backend_port":8081,"strip_listen_path":true}')"
case "$code" in 200|201) ;; *) fail "POST /proxies returned $code: $(head -c 400 "$work/last-body")" ;; esac
ok=0
for _ in $(seq 1 30); do
  if [ "$(http_status "http://127.0.0.1:$http_port/db-e2e/x")" = 200 ] && grep -q '"backend":"ok"' "$work/last-body"; then ok=1; break; fi
  sleep 1
done
[ "$ok" = 1 ] || fail "proxy created through the admin API never served 200"
migrations="$(compose_p "$s2" "$backend_fixture" -- exec -T postgres sh -c 'psql -X -At -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c "select count(*) from _ferrum_migrations"')"
[ "${migrations:-0}" -ge 1 ] 2>/dev/null || fail "no rows in _ferrum_migrations (got '$migrations')"
# Admin restrictions (products.edge.admin.readOnly / jwtAudience) reach Edge from edge.env: the
# bundle sets neither in `environment`, so no blank or default entry overrides them.
printf 'FERRUM_ADMIN_JWT_AUDIENCE=bastion-e2e-admin\nFERRUM_ADMIN_READ_ONLY=true\n' >> "$s2/secrets/edge.env"
compose_p "$s2" "$backend_fixture" -- up -d --wait --wait-timeout 240 >&2 || { compose_p "$s2" "$backend_fixture" -- logs --no-color edge >&2 || true; fail "scenario 2 up with admin restrictions"; }
readonly_body='{"id":"e2e-db-readonly","listen_path":"/db-readonly","backend_scheme":"http","backend_host":"backend","backend_port":8081}'
hdr="$(auth_header "$(mint_admin_jwt "$s2/secrets/edge.env")")"
code="$(http_status "http://127.0.0.1:$admin_port/proxies" -X POST -H "@$hdr" \
  -H 'Content-Type: application/json' -H 'X-Ferrum-Namespace: ferrum' -d "$readonly_body")"
[ "$code" = 401 ] || fail "POST /proxies without the admin audience returned $code, expected 401"
hdr="$(auth_header "$(mint_admin_jwt "$s2/secrets/edge.env" bastion-e2e-admin)")"
code="$(http_status "http://127.0.0.1:$admin_port/proxies" -X POST -H "@$hdr" \
  -H 'Content-Type: application/json' -H 'X-Ferrum-Namespace: ferrum' -d "$readonly_body")"
[ "$code" = 403 ] || fail "POST /proxies in read-only mode returned $code, expected 403"
expect_status 200 "http://127.0.0.1:$admin_port/proxies/e2e-db-backend" -H "@$hdr" -H 'X-Ferrum-Namespace: ferrum'
rm -f -- "$hdr"
assert_labels "$p2" edge
assert_labels "$p2" postgres
capture_evidence "$s2" "$p2" scenario-2-database "$backend_fixture"
compose_p "$s2" "$backend_fixture" -- down -v --remove-orphans >&2
assert_gone "$p2"
t1="$(now)"
record 2 "edge database mode + postgres" PASS "$(elapsed "$t0" "$t1")" \
  "up --wait; /health 200; admin JWT POST /proxies; proxied 200 via DB-sourced route; _ferrum_migrations rows=$migrations; read-only + audience from edge.env: POST without aud 401, with aud 403, GET 200; labels; down -v clean"

# =================================================================================================
# Scenario 3: full local suite
# =================================================================================================
log "scenario 3: full local suite edge+postgres+foundry+nexus"
s3="$(new_scenario suite)"
pg_pw="$(rand_hex 24)"
nexus_pw="$(rand_hex 24)"
admin_secret="$(rand_hex 32)"
edge_secrets "$s3" "$admin_secret" "postgres://ferrum:$pg_pw@postgres:5432/ferrum?sslmode=disable"
postgres_secrets "$s3" "$pg_pw" "$nexus_pw"
{
  printf 'FERRUM_BFF_AUTH_TOKEN=%s\n' "$(rand_hex 32)"
  printf 'FERRUM_JWT_SECRET=%s\n' "$admin_secret"
} | write_secret_file "$s3/secrets/foundry.env"
{
  printf 'FERRUM_ADMIN_JWT_SECRET=%s\n' "$admin_secret"
  printf 'NEXUS_BOOTSTRAP_TOKEN=%s\n' "$(rand_hex 32)"
  printf 'NEXUS_DB_URL=postgres://nexus:%s@postgres:5432/nexus\n' "$nexus_pw"
  printf 'NEXUS_SECRET_KEY=%s\n' "$(rand_hex 32)"
} | write_secret_file "$s3/secrets/nexus.env"
p3="bastion-e2e-suite-$run_id"
write_bastion_env "$s3" "$p3" edge,postgres,foundry,nexus database "FERRUM_NEXUS_DB_DRIVER=postgres"
t0="$(now)"
compose_p "$s3" -- up -d --wait --wait-timeout 300 >&2 || { compose_p "$s3" -- logs --no-color >&2 || true; fail "scenario 3 up"; }
expect_status 200 "http://127.0.0.1:$admin_port/health"
expect_status 200 "http://127.0.0.1:$foundry_port/api/health/ready"
expect_status 200 "http://127.0.0.1:$nexus_port/api/health"
grep -Eq '"status":"(ok|degraded)"' "$work/last-body" || fail "nexus /api/health body: $(head -c 400 "$work/last-body")"
ok=0
for _ in $(seq 1 30); do
  if [ "$(http_status "http://127.0.0.1:$nexus_port/api/health/edge")" = 200 ] && grep -q '"status":"ok"' "$work/last-body"; then ok=1; break; fi
  sleep 2
done
[ "$ok" = 1 ] || fail "nexus /api/health/edge never reported ok: $(head -c 600 "$work/last-body")"
# Foundry static (evaluation) login with the BFF token.
bff_token="$(sed -n 's/^FERRUM_BFF_AUTH_TOKEN=//p' "$s3/secrets/foundry.env")"
login_code="$(http_status "http://127.0.0.1:$foundry_port/api/auth/login" -X POST -H 'Content-Type: application/json' \
  --data-binary @- <<<"{\"token\":\"$bff_token\"}")"
case "$login_code" in 200|204) ;; *) fail "Foundry static login returned $login_code" ;; esac
nexus_db="$(compose_p "$s3" -- exec -T postgres sh -c 'psql -X -At -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c "select count(*) from pg_database where datname = '"'"'nexus'"'"'"')"
[ "$nexus_db" = 1 ] || fail "nexus database was not created by postgres-init"
for svc in edge postgres foundry nexus; do assert_labels "$p3" "$svc"; done
t1="$(now)"
record 3 "full local suite: edge (database) + postgres + foundry (static, evaluation) + nexus (postgres)" PASS "$(elapsed "$t0" "$t1")" \
  "up --wait; Foundry /api/health/ready 200; Nexus /api/health 200; Nexus /api/health/edge status ok; Foundry static login HTTP $login_code; nexus DB created by postgres-init; labels + read-only rootfs on all 4"

# =================================================================================================
# Scenario 4: idempotency
# =================================================================================================
log "scenario 4: idempotent second up"
ids_before="$(docker ps -aq --no-trunc --filter "label=com.docker.compose.project=$p3" | sort)"
running_before="$(docker ps -q --no-trunc --filter "label=com.docker.compose.project=$p3" | sort)"
t0="$(now)"
compose_p "$s3" -- up -d --wait --wait-timeout 180 > "$work/up2.out" 2>&1 || { cat "$work/up2.out" >&2; fail "second up failed"; }
t1="$(now)"
ids_after="$(docker ps -aq --no-trunc --filter "label=com.docker.compose.project=$p3" | sort)"
running_after="$(docker ps -q --no-trunc --filter "label=com.docker.compose.project=$p3" | sort)"
[ "$ids_before" = "$ids_after" ] || { cat "$work/up2.out" >&2; fail "second up changed the container set"; }
[ "$running_before" = "$running_after" ] || fail "second up changed the running container set"
if grep -Eq 'Recreat|Creat' "$work/up2.out"; then cat "$work/up2.out" >&2; fail "second up created or recreated containers"; fi
expect_status 200 "http://127.0.0.1:$foundry_port/api/health/ready"
record 4 "idempotency: second \`up -d --wait\` on scenario 3" PASS "$(elapsed "$t0" "$t1")" \
  "identical container IDs (running and one-shot); no Created/Recreated events; Foundry still ready"

# =================================================================================================
# Scenario 5: teardown
# =================================================================================================
log "scenario 5: teardown"
capture_evidence "$s3" "$p3" scenario-3-suite
t0="$(now)"
compose_p "$s3" -- down -v --remove-orphans >&2
assert_gone "$p3"
t1="$(now)"
record 5 "teardown: \`down -v --remove-orphans\` of scenario 3" PASS "$(elapsed "$t0" "$t1")" \
  "no containers, networks or volumes left with the project label"

# =================================================================================================
# Scenario 6: HTTP/3 overlay selected through COMPOSE_FILE in bastion.env (documented mechanism),
# on a non-default HTTPS port: Edge must listen on and advertise the published port (N:N).
# =================================================================================================
log "scenario 6: HTTP/3 overlay on port $h3_port"
s6="$(new_scenario http3)"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj /CN=localhost \
  -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" -keyout "$s6/tls.key" -out "$s6/tls.crt" 2>/dev/null
{
  printf 'FERRUM_ADMIN_JWT_SECRET=%s\n' "$(rand_hex 32)"
  printf 'FERRUM_FRONTEND_TLS_CERT_SOURCE="%s"\n' "$(cat "$s6/tls.crt")"
  printf 'FERRUM_FRONTEND_TLS_KEY_SOURCE="%s"\n' "$(cat "$s6/tls.key")"
} | write_secret_file "$s6/secrets/edge.env"
rm -f "$s6/tls.key"
sed -e 's/"e2e-backend"/"e2e-h3-backend"/' -e 's#listen_path: "/e2e"#listen_path: "/h3"#' "$s1/resources.yaml" > "$s6/resources.yaml"
chmod 0644 "$s6/resources.yaml"
p6="bastion-e2e-http3-$run_id"
# COMPOSE_FILE entries are relative to the bundle directory; the test backend fixture is absolute.
write_bastion_env "$s6" "$p6" edge file "COMPOSE_FILE=compose.yaml:compose.http3.yaml:$backend_fixture" \
  "FERRUM_EDGE_CONFIG_FILE=$s6/resources.yaml"
sed -i.bak -e 's/^FERRUM_EDGE_ENABLE_HTTP3=false$/FERRUM_EDGE_ENABLE_HTTP3=true/' \
  -e "s/^FERRUM_EDGE_HTTPS_PORT=.*/FERRUM_EDGE_HTTPS_PORT=$h3_port/" "$s6/bastion.env" && rm -f "$s6/bastion.env.bak"
grep -qx "FERRUM_EDGE_HTTPS_PORT=$h3_port" "$s6/bastion.env" || fail "scenario 6 bastion.env lacks the HTTPS port"
compose6() { ( cd "$bundle" && "${compose_cmd[@]}" --env-file "$s6/bastion.env" "$@" ); }
t0="$(now)"
compose6 up -d --wait --wait-timeout 180 >&2 || { compose6 logs --no-color edge >&2 || true; fail "scenario 6 up"; }
udp="$(docker port "$p6-edge-1" "$h3_port/udp" 2>/dev/null || true)"
tcp="$(docker port "$p6-edge-1" "$h3_port/tcp" 2>/dev/null || true)"
[ "$udp" = "127.0.0.1:$h3_port" ] || fail "container $h3_port/udp is not published N:N (got '$udp')"
[ "$tcp" = "127.0.0.1:$h3_port" ] || fail "container $h3_port/tcp is not published N:N (got '$tcp')"
ok=0
for _ in $(seq 1 20); do
  if compose6 logs --no-color edge 2>&1 | grep -q 'HTTP/3 (QUIC) listener started'; then ok=1; break; fi
  sleep 1
done
[ "$ok" = 1 ] || fail "Edge did not start its QUIC listener"
# Alt-Svc is attached to proxied responses once the QUIC listener is live (docs/http3.md:41-45).
alt_svc=""
for _ in $(seq 1 20); do
  code="$(curl -sS -k --max-time 10 -D "$work/h3-headers" -o "$work/last-body" -w '%{http_code}' \
    "https://127.0.0.1:$h3_port/h3/hello" || echo 000)"
  alt_svc="$(tr -d '\r' < "$work/h3-headers" 2>/dev/null | sed -n 's/^[Aa][Ll][Tt]-[Ss][Vv][Cc]: *//p' | head -1)"
  [ "$code" = 200 ] && [ -n "$alt_svc" ] && break
  sleep 0.5
done
[ "$code" = 200 ] || fail "HTTPS request through Edge on $h3_port returned $code"
grep -q '"backend":"ok"' "$work/last-body" || fail "proxied body unexpected: $(cat "$work/last-body")"
case "$alt_svc" in
  "h3=\":$h3_port\""*) ;;
  *) fail "Alt-Svc '$alt_svc' does not advertise the published port $h3_port" ;;
esac
capture_evidence "$s6" "$p6" scenario-6-http3 "$bundle/compose.http3.yaml" "$backend_fixture"
compose6 down -v --remove-orphans >&2
assert_gone "$p6"
t1="$(now)"
record 6 "HTTP/3 overlay via COMPOSE_FILE on non-default port $h3_port (inline-PEM frontend TLS in edge.env)" PASS "$(elapsed "$t0" "$t1")" \
  "$h3_port/tcp and $h3_port/udp published N:N; QUIC listener started; HTTPS GET /h3/hello 200 from backend with Alt-Svc: $alt_svc; down -v clean"

overall="PASS"
log "all scenarios passed"
