#!/usr/bin/env bash
# Real end-to-end test of the ferrum-bastion CLI against Docker Compose. Unlike
# tests/e2e/compose/run.sh (which drives the bundle by hand), every step here goes through the CLI
# exactly as a customer would: validate, lock, plan, deploy, verify, status, drift, history,
# destroy. Scenarios, on real containers:
#   1. stack A (examples/local-compose: Edge database mode + PostgreSQL + Foundry): validate, lock,
#      lock --check, plan -o json, deploy, verify, status; Foundry ready and Edge admin healthy
#   2. idempotency: a second deploy recreates no container
#   3. drift: clean after deploy; a stopped service is reported (exit != 0); deploy repairs it
#   4. secret leak scan: no generated secret value appears in CLI output, the lockfile, rendered
#      bundles, run records or history; secret store files are 0600 in a 0700 directory
#   5. destroy: refused without --confirm (exit 5); with --confirm --delete-data nothing is left
#   6. stack B (file mode + HTTP/3 + generated frontend TLS on non-default port): tcp+udp published
#      N:N, QUIC listener started, HTTPS 200 through Edge with Alt-Svc for the published port, and a
#      real HTTP/3 request with the Ferrum Anvil CLI when BASTION_E2E_ANVIL is set (else SKIPPED)
#   7. stack C (examples/local-compose on other ports): the first deploy fails while another
#      container holds the proxy port, leaving Edge attached to no network; after the port is
#      released, the printed `deploy --resume` recreates only Edge (PostgreSQL container and volume
#      unchanged), Edge and Foundry answer 200, and a second deploy recreates nothing
#
# Requirements: docker (+ Compose v2), curl, python3, cargo (or BASTION_BIN).
# Environment:
#   BASTION_BIN          ferrum-bastion binary (default: cargo build --release, target/release/...)
#   BASTION_E2E_EXAMPLES directory of the example stacks (default: examples/ of this checkout; the
#                        release build passes the ones extracted from the bundles archive)
#   BASTION_E2E_ANVIL    path to the `anvil` CLI (ferrum-anvil 1.0.0) for the HTTP/3 request
#   BASTION_E2E_H3_PORT  HTTPS/QUIC port for stack B (default 18443)
#   BASTION_E2E_COLLISION_PORT  first of the four ports stack C publishes (default 18100)
#   BASTION_E2E_RESULTS  results file (default tests/e2e/cli/RESULTS.md; "-" disables)
#   BASTION_E2E_KEEP=1   keep the work directory (secrets are throwaway test values)
# The work directory is tests/e2e/cli/.work/compose (git-ignored). It must be shared with the Docker VM
# (Docker Desktop/colima share the home directory and mounted volumes by default, not /tmp).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../../.." && pwd)"
examples="${BASTION_E2E_EXAMPLES:-$repo_root/examples}"
results_file="${BASTION_E2E_RESULTS:-$here/RESULTS.md}"
h3_port="${BASTION_E2E_H3_PORT:-18443}"
c_port="${BASTION_E2E_COLLISION_PORT:-18100}"
holder=""
anvil="${BASTION_E2E_ANVIL:-}"

log() { printf '[e2e-cli] %s\n' "$*" >&2; }
fail() { log "FAIL: $*"; overall=FAIL; finish; exit 1; }

for tool in docker curl python3; do
  command -v "$tool" >/dev/null 2>&1 || { log "$tool is required"; exit 6; }
done

if [ -n "${BASTION_BIN:-}" ]; then
  bin="$BASTION_BIN"
else
  (cd "$repo_root" && cargo build --release --locked --quiet) || { log "cargo build failed"; exit 1; }
  bin="$repo_root/target/release/ferrum-bastion"
fi
[ -x "$bin" ] || { log "no executable at $bin"; exit 6; }

now() { if [ -n "${EPOCHREALTIME:-}" ]; then printf '%s' "${EPOCHREALTIME/,/.}"; else date +%s; fi; }
elapsed() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.1f", b - a }'; }

work="$here/.work/compose"
rm -rf "$work"
mkdir -p "$work/out"
rows=()
overall=PASS
record() { rows+=("| $1 | $2 | $3 | $4 | $5 |"); }

finish() {
  [ -z "$holder" ] || docker rm -f -v "$holder" >/dev/null 2>&1 || true
  for d in "$work/a" "$work/b" "$work/c"; do
    if [ -f "$d/ferrum-stack.yaml" ] && [ -d "$d/.bastion/deployed" ]; then
      (cd "$d" && "$bin" destroy --env dev --confirm dev --delete-data --non-interactive >/dev/null 2>&1) || true
    fi
  done
  [ "$results_file" = "-" ] && return 0
  {
    echo "# CLI end-to-end results (Compose)"
    echo
    echo "Written by \`tests/e2e/cli/compose.sh\` on every run (real measurements; never edited by hand)."
    echo "Every step runs the \`ferrum-bastion\` binary; nothing is applied with docker compose directly."
    echo
    echo "| Field | Value |"
    echo "|---|---|"
    echo "| Date (UTC) | $(date -u +%Y-%m-%dT%H:%M:%SZ) |"
    echo "| Overall | $overall |"
    echo "| Host | $(uname -sr) $(uname -m); Docker server $(docker version --format '{{.Server.Os}}/{{.Server.Arch}}' 2>/dev/null || echo unknown) |"
    echo "| Docker | $(docker version --format '{{.Server.Version}}' 2>/dev/null || echo unknown) |"
    echo "| ferrum-bastion | $("$bin" --version 2>/dev/null || echo unknown) |"
    echo "| Bastion commit | $(source_commit) |"
    echo "| Stack A suite / lock digest | ${lock_a:-not reached} |"
    echo "| Anvil | ${anvil_version:-not used} |"
    echo
    echo "| # | Scenario | Result | Wall clock (s) | Checks |"
    echo "|---|---|---|---|---|"
    printf '%s\n' ${rows[@]+"${rows[@]}"}
  } > "$results_file"
  if [ "${BASTION_E2E_KEEP:-0}" != 1 ]; then rm -rf "$work"; fi
}

# run <name> <expected exit> <args...>: run the CLI in $PWD, capture stdout/stderr under out/.
run() {
  local name="$1" want="$2" rc=0
  shift 2
  "$bin" "$@" >"$work/out/$name.out" 2>"$work/out/$name.err" || rc=$?
  if [ "$rc" != "$want" ]; then
    log "ferrum-bastion $* exited $rc (expected $want)"
    sed 's/^/  | /' "$work/out/$name.err" "$work/out/$name.out" | tail -40 >&2
    fail "$name"
  fi
}

json_get() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2], {"d": d}))' "$@"; }
# The commit the binary was built from, marked "+local changes" when tracked files other than the
# results files differ from it.
source_commit() {
  local c
  c="$(git -C "$repo_root" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
  git -C "$repo_root" diff --quiet HEAD -- . ':(exclude)*RESULTS*.md' 2>/dev/null || c="$c +local changes"
  echo "$c"
}

ids() { docker ps -aq --no-trunc --filter "label=com.docker.compose.project=$1" | sort; }

# ---- stack A ----------------------------------------------------------------------------------
mkdir -p "$work/a"
cp -R "$examples/local-compose/." "$work/a/"
cd "$work/a"
project=demo_dev

log "scenario 1: validate, lock, plan, deploy, verify, status"
t0="$(now)"
run validate 0 validate
run lock 0 lock
[ -f ferrum-stack.lock ] || fail "lock wrote no ferrum-stack.lock"
run lock-check 0 lock --check
run plan 0 plan --env dev -o json
[ "$(json_get "$work/out/plan.out" 'd["kind"]')" = Plan ] || fail "plan -o json kind is not Plan"
lock_a="$(grep -m1 '^  suite:' ferrum-stack.yaml | awk '{print $2}' | tr -d '"') / \`$(json_get "$work/out/plan.out" 'd["lockDigest"]')\`"
run deploy-1 0 deploy --env dev --non-interactive
run verify 0 verify --env dev -o json
[ "$(json_get "$work/out/verify.out" 'd["kind"], d["ok"]')" = "('VerifyReport', True)" ] || fail "verify did not report ok"
run status 0 status --env dev -o json
code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 http://127.0.0.1:3000/api/health/ready || echo 000)"
[ "$code" = 200 ] || fail "Foundry /api/health/ready returned $code"
code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 http://127.0.0.1:9000/health || echo 000)"
[ "$code" = 200 ] || fail "Edge admin /health returned $code"
admin_bind="$(docker port "$project-edge-1" 9000/tcp 2>/dev/null | head -1)"
[ "$admin_bind" = "127.0.0.1:9000" ] || fail "admin port published as '$admin_bind', expected 127.0.0.1:9000"
target_label="$(docker inspect --format '{{index .Config.Labels "com.ferrumedge.bastion.target"}}' "$project-edge-1" 2>/dev/null || true)"
[ "$target_label" = "local" ] || fail "edge container com.ferrumedge.bastion.target='$target_label', expected local"
live_daemon_id="$(docker info --format '{{.ID}}' 2>/dev/null || true)"
rec_daemon_id="$(json_get ".bastion/deployments/demo/dev/local.json" 'd.get("composeDaemonId", "")')"
[ -n "$live_daemon_id" ] && [ "$rec_daemon_id" = "$live_daemon_id" ] || fail "deployment record composeDaemonId='$rec_daemon_id' did not match docker info ID '$live_daemon_id'"
t1="$(now)"
record 1 "stack A deploy through the CLI (Edge database + PostgreSQL + Foundry)" PASS "$(elapsed "$t0" "$t1")" \
  "validate; lock; lock --check; plan -o json; deploy exit 0; verify exit 0; status; Foundry ready 200; Edge admin /health 200 on 127.0.0.1 only; com.ferrumedge.bastion.target=local and composeDaemonId verified"

log "scenario 2: idempotency"
t0="$(now)"
before="$(ids "$project")"
run deploy-2 0 deploy --env dev --non-interactive
after="$(ids "$project")"
[ -n "$before" ] && [ "$before" = "$after" ] || fail "second deploy changed container IDs"
t1="$(now)"
record 2 "idempotency: second \`deploy\`" PASS "$(elapsed "$t0" "$t1")" "identical container IDs (running and one-shot)"

log "scenario 3: drift"
t0="$(now)"
run drift-clean 0 drift --env dev --fail-on-drift -o json
docker stop "$project-foundry-1" >/dev/null
rc=0; "$bin" drift --env dev --fail-on-drift -o json >"$work/out/drift-dirty.out" 2>"$work/out/drift-dirty.err" || rc=$?
[ "$rc" != 0 ] || fail "drift did not report the stopped Foundry container"
[ "$(json_get "$work/out/drift-dirty.out" '[i["status"] for i in d["items"] if i["resource"] == "service foundry"]')" = "['drifted']" ] \
  || fail "drift report does not mark foundry as drifted"
run deploy-3 0 deploy --env dev --non-interactive
run drift-repaired 0 drift --env dev --fail-on-drift -o json
t1="$(now)"
record 3 "drift: stopped service" PASS "$(elapsed "$t0" "$t1")" "--fail-on-drift: clean after deploy (exit 0); stopped foundry marked drifted (exit $rc); deploy repairs; clean again"

log "scenario 4: secret leak scan"
t0="$(now)"
store=".bastion/secrets/demo/dev"
[ "$(stat -c '%a' "$store" 2>/dev/null || stat -f '%Lp' "$store")" = 700 ] || fail "$store is not 0700"
while IFS= read -r f; do
  m="$(stat -c '%a' "$f" 2>/dev/null || stat -f '%Lp' "$f")"
  [ "$m" = 600 ] || fail "$f has mode $m, expected 600"
done < <(find "$store" -type f)
python3 - "$store" "$work/out" ferrum-stack.lock .bastion <<'PY' || fail "a secret value leaked (see above)"
import os, re, sys
store, outdir, lock, state = sys.argv[1:5]
values = set()
for name in os.listdir(store):
    p = os.path.join(store, name)
    with open(p, encoding="utf-8", errors="replace") as fh:
        text = fh.read()
    if name.endswith(".key"):
        body = "".join(l for l in text.splitlines() if l and not l.startswith("-----"))
        if len(body) >= 32:
            values.add(body[:48])
        continue
    for line in text.splitlines():
        m = re.match(r"^[A-Za-z_][A-Za-z0-9_]*=(.*)$", line)
        if m:
            v = m.group(1).strip().strip('"')
            # skip non-secret settings (ports, names, booleans) that also live in env files
            if len(v) >= 16 and not v.startswith(("/", "http")):
                values.add(v)
if len(values) < 3:
    print(f"only {len(values)} secret values found in {store}; scan would prove nothing")
    sys.exit(1)
targets = [lock]
for root in (outdir, state):
    for d, _, files in os.walk(root):
        if os.path.abspath(d).startswith(os.path.abspath(store)):
            continue
        targets += [os.path.join(d, f) for f in files]
leaks = []
for t in targets:
    with open(t, encoding="utf-8", errors="replace") as fh:
        data = fh.read()
    for v in values:
        if v in data:
            leaks.append(t)
for t in sorted(set(leaks)):
    print("LEAK in", t)
print(f"scanned {len(targets)} files for {len(values)} secret values")
sys.exit(1 if leaks else 0)
PY
t1="$(now)"
record 4 "secret leak scan" PASS "$(elapsed "$t0" "$t1")" \
  "store 0700, files 0600; no generated secret value in CLI stdout/stderr, ferrum-stack.lock, rendered bundles, run records or history"

log "scenario 5: destroy"
t0="$(now)"
run destroy-refused 5 destroy --env dev --non-interactive
[ -n "$(ids "$project")" ] || fail "refused destroy removed containers"
run destroy 0 destroy --env dev --confirm dev --delete-data --non-interactive
[ -z "$(ids "$project")" ] || fail "containers left after destroy"
[ -z "$(docker volume ls -q --filter "label=com.docker.compose.project=$project")" ] || fail "volumes left after destroy --delete-data"
[ -z "$(docker network ls -q --filter "label=com.docker.compose.project=$project")" ] || fail "networks left after destroy"
run history 0 history --env dev -o json
t1="$(now)"
record 5 "destroy" PASS "$(elapsed "$t0" "$t1")" \
  "without --confirm: exit 5, nothing removed; --confirm dev --delete-data: no containers, volumes or networks left; history readable"

# ---- stack B: file mode + HTTP/3 --------------------------------------------------------------
log "scenario 6: HTTP/3 on port $h3_port"
t0="$(now)"
mkdir -p "$work/b/gateway"
cd "$work/b"
cat > ferrum-stack.yaml <<EOF
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: h3demo
  organization: example
spec:
  suite: "2026.12.3"
  profile: local
  products:
    edge:
      enabled: true
      mode: file
      configFile: gateway/resources.yaml
      http3: true
      frontendTls: {mode: generated}
    foundry:
      enabled: true
  environments:
    - name: dev
      targets:
        - name: local
          type: compose
          compose:
            bindAddress: 127.0.0.1
            ports: {proxyHttp: 18000, proxyHttps: $h3_port, admin: 19000, foundry: 13000}
EOF
# Gateway configuration is the customer's (ADR-0005): one route to Foundry inside the project.
cat > gateway/resources.yaml <<'EOF'
version: "1"
proxies:
  - id: "h3-foundry"
    name: "Foundry readiness over the Edge proxy"
    listen_path: "/h3"
    backend_scheme: http
    backend_host: "foundry"
    backend_port: 8080          # Foundry listens on 8080 in the container
    strip_listen_path: true
consumers: []
plugin_configs: []
upstreams: []
EOF
project=h3demo_dev
run b-validate 0 validate
run b-lock 0 lock
run b-deploy 0 deploy --env dev --non-interactive
udp="$(docker port "$project-edge-1" "$h3_port/udp" 2>/dev/null || true)"
tcp="$(docker port "$project-edge-1" "$h3_port/tcp" 2>/dev/null || true)"
[ "$udp" = "127.0.0.1:$h3_port" ] || fail "$h3_port/udp not published N:N (got '$udp')"
[ "$tcp" = "127.0.0.1:$h3_port" ] || fail "$h3_port/tcp not published N:N (got '$tcp')"
ok=0
for _ in $(seq 1 30); do
  if docker logs "$project-edge-1" 2>&1 | grep -q 'HTTP/3 (QUIC) listener started'; then ok=1; break; fi
  sleep 1
done
[ "$ok" = 1 ] || fail "Edge did not start its QUIC listener"
chain=".bastion/secrets/h3demo/dev/edge-frontend-tls.crt"
[ -f "$chain" ] || chain="$(find .bastion/secrets/h3demo/dev -name '*.crt' | head -1)"
[ -f "$chain" ] || fail "no generated frontend certificate in the secret store"
code=000; alt_svc=""
for _ in $(seq 1 20); do
  code="$(curl -sS --cacert "$chain" --max-time 10 -D "$work/h3-headers" -o /dev/null -w '%{http_code}' \
    "https://localhost:$h3_port/h3/api/health/ready" || echo 000)"
  alt_svc="$(tr -d '\r' < "$work/h3-headers" 2>/dev/null | sed -n 's/^[Aa][Ll][Tt]-[Ss][Vv][Cc]: *//p' | head -1)"
  [ "$code" = 200 ] && [ -n "$alt_svc" ] && break
  sleep 1
done
[ "$code" = 200 ] || fail "HTTPS through Edge returned $code"
case "$alt_svc" in "h3=\":$h3_port\""*) ;; *) fail "Alt-Svc '$alt_svc' does not advertise $h3_port" ;; esac
# QUIC probe: a long-header packet with an unknown version must be answered with a Version
# Negotiation packet listing the server's versions (RFC 9000 section 6). Sent from a container on
# the project network (an image already on this machine; never pulled) and from the host.
cat > "$work/quic_probe.py" <<'PY'
import os, socket, struct, sys
host, port = sys.argv[1], int(sys.argv[2])
dcid, scid = os.urandom(8), os.urandom(8)
pkt = bytes([0xC0]) + struct.pack("!I", 0x1A2A3A4A) + bytes([8]) + dcid + bytes([8]) + scid
pkt += b"\0" * (1200 - len(pkt))
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.settimeout(3)
for _ in range(3):
    s.sendto(pkt, (socket.gethostbyname(host), port))
    try:
        data, _ = s.recvfrom(4096)
    except socket.timeout:
        continue
    if data[0] & 0x80 and data[1:5] == b"\0\0\0\0":
        off = 5 + 1 + data[5]
        off += 1 + data[off]
        vs = [struct.unpack("!I", data[i:i + 4])[0] for i in range(off, len(data) - 3, 4)]
        print(",".join(f"0x{v:08x}" for v in vs))
        sys.exit(0 if 1 in vs else 1)
sys.exit(2)
PY
py_image="${BASTION_E2E_PY_IMAGE:-python:3.12-bookworm}"
quic_check="in-network QUIC probe SKIPPED ($py_image not present locally)"
if docker image inspect "$py_image" >/dev/null 2>&1; then
  versions="$(docker run --rm --pull never --network "${project}_bastion" -v "$work/quic_probe.py:/probe.py:ro" \
    "$py_image" python3 /probe.py edge "$h3_port" 2>/dev/null)" || fail "Edge did not answer QUIC on edge:$h3_port inside the project network"
  quic_check="QUIC Version Negotiation from edge:$h3_port inside the project network lists v1 ($versions)"
fi
result=PASS
h3_check="Anvil HTTP/3 request SKIPPED (BASTION_E2E_ANVIL not set)"
if [ -n "$anvil" ] && ! python3 "$work/quic_probe.py" 127.0.0.1 "$h3_port" >/dev/null 2>&1; then
  h3_check="Anvil HTTP/3 request SKIPPED: the host gets no QUIC answer on 127.0.0.1:$h3_port/udp (the Docker VM port forwarder does not forward UDP; colima portForwarder: ssh)"
  result="PASS (host HTTP/3 request SKIPPED)"
elif [ -n "$anvil" ]; then
  anvil_version="$("$anvil" --version 2>/dev/null | head -1)"
  export ANVIL_DATA_DIR="$work/anvil"
  printf 'e2e-throwaway-passphrase\n' | "$anvil" profile create e2e --passphrase-stdin >/dev/null 2>&1 \
    || fail "anvil profile create failed"
  rc=0
  # 127.0.0.1, not localhost: the port is published on IPv4 only and localhost may resolve to ::1.
  printf 'e2e-throwaway-passphrase\n' | SSL_CERT_FILE="$PWD/$chain" "$anvil" send --passphrase-stdin \
    --url "https://127.0.0.1:$h3_port/h3/api/health/ready" --http-version http3 --json \
    >"$work/out/anvil-h3.json" 2>"$work/out/anvil-h3.err" || rc=$?
  [ "$rc" = 0 ] || { sed 's/^/  | /' "$work/out/anvil-h3.err" | tail -20 >&2; fail "anvil send over HTTP/3 exited $rc"; }
  # A completed transport, response HTTP/3 200 and an h3 attempt with status 200 (offline fixtures:
  # tests/unit/test_anvil_h3_check.py).
  python3 "$here/anvil_h3_check.py" "$work/out/anvil-h3.json" || fail "Anvil record does not show an HTTP/3 200"
  h3_check="real HTTP/3 GET with Anvil (--http-version http3, CA = generated chain): 200"
else
  result="PASS (host HTTP/3 request SKIPPED)"
fi
run b-destroy 0 destroy --env dev --confirm dev --delete-data --non-interactive
[ -z "$(ids "$project")" ] || fail "stack B containers left after destroy"
t1="$(now)"
record 6 "stack B: file mode + HTTP/3 + generated frontend TLS on $h3_port" "$result" "$(elapsed "$t0" "$t1")" \
  "$h3_port tcp+udp N:N; QUIC listener started; HTTPS 200 (CA-verified) with Alt-Svc: $alt_svc; $quic_check; $h3_check; destroy clean"

# ---- stack C: a port collision during the first deploy, then resume ------------------------------
log "scenario 7: resume after a released port collision on $c_port"
t0="$(now)"
mkdir -p "$work/c"
cp -R "$examples/local-compose/." "$work/c/"
cd "$work/c"
sed -e 's/^  name: demo$/  name: portc/' \
  -e "s/ports: {proxyHttp: 8000, proxyHttps: 8443, admin: 9000, foundry: 3000}/ports: {proxyHttp: $c_port, proxyHttps: $((c_port + 1)), admin: $((c_port + 2)), foundry: $((c_port + 3))}/" \
  ferrum-stack.yaml > ferrum-stack.yaml.new && mv ferrum-stack.yaml.new ferrum-stack.yaml
{ grep -q "proxyHttp: $c_port," ferrum-stack.yaml && grep -q '^  name: portc$' ferrum-stack.yaml; } \
  || fail "could not move stack C to its own name and ports"
project=portc_dev
run c-validate 0 validate
run c-lock 0 lock
run c-render 0 render --env dev
c_env="$(find rendered -path '*/dev/local/bastion.env' | head -1)"
pg_image="$(sed -n 's/^POSTGRES_IMAGE=//p' "$c_env" | tr -d "\"'" | head -1)"
[ -n "$pg_image" ] || fail "no POSTGRES_IMAGE in $c_env"
# Hold the proxy port with a container (a host listener does not collide inside a Docker VM),
# using the catalog-pinned PostgreSQL image the stack pulls anyway.
# The holder is tracked by the ID `docker run` printed, so cleanup never touches another container.
holder="$(docker run -d --rm -p "127.0.0.1:$c_port:80" --entrypoint sleep "$pg_image" 600)" \
  || { holder=""; fail "could not start the port holder on $c_port"; }
run c-deploy-1 1 deploy --env dev --non-interactive
grep -q "port is already allocated\|address already in use" "$work/out/c-deploy-1.out" "$work/out/c-deploy-1.err" \
  || fail "first deploy failed for another reason than the port collision"
rid="$(cat "$work/out/c-deploy-1.out" "$work/out/c-deploy-1.err" | sed -n 's/.*deploy --env dev --resume \([^ ]*\).*/\1/p' | head -1)"
[ -n "$rid" ] || fail "first deploy printed no resume command"
edge_nets="$(docker inspect --format '{{len .NetworkSettings.Networks}}' "$project-edge-1" 2>/dev/null || echo missing)"
edge_id="$(docker inspect --format '{{.Id}}' "$project-edge-1" 2>/dev/null || true)"
pg_id="$(docker inspect --format '{{.Id}}' "$project-postgres-1")"
pg_vol="$(docker volume inspect --format '{{.CreatedAt}}' "${project}_postgres-data")"
# -v: the image declares a volume for its data, so the holder got an anonymous one, which `docker rm -f`
# would leave behind. Only this container's own volumes go.
holder_vols="$(docker inspect --format '{{range .Mounts}}{{if eq .Type "volume"}}{{.Name}} {{end}}{{end}}' "$holder")"
docker rm -f -v "$holder" >/dev/null
holder=""
for v in $holder_vols; do
  for _ in $(seq 1 20); do docker volume inspect "$v" >/dev/null 2>&1 || break; sleep 0.5; done # --rm removes it too, in the background
  ! docker volume inspect "$v" >/dev/null 2>&1 || fail "the port holder's volume $v is left"
done
run c-resume 0 deploy --env dev --resume "$rid" --non-interactive
c_result=PASS
c_repair="detached Edge replaced (new container ID)"
if [ "$edge_nets" = 0 ]; then
  # The state of issue #5: the resume must have replaced exactly that container.
  grep -q "recreated $project-edge-1" "$work/out/c-resume.out" "$work/out/c-resume.err" \
    || fail "resume did not report recreating the detached Edge container"
  [ "$(docker inspect --format '{{.Id}}' "$project-edge-1")" != "$edge_id" ] || fail "resume kept the detached Edge container"
else
  # This Docker kept Edge attached (or did not create it): the repair itself was not exercised.
  c_result="PASS (repair check SKIPPED)"
  c_repair="repair check SKIPPED: Edge had '$edge_nets' networks after the failed deploy, so Docker did not leave it detached"
fi
[ "$(docker inspect --format '{{len .NetworkSettings.Networks}}' "$project-edge-1")" = 1 ] || fail "Edge is not attached to its network after resume"
[ "$(docker inspect --format '{{.Id}}' "$project-postgres-1")" = "$pg_id" ] || fail "resume recreated the PostgreSQL container"
[ "$(docker volume inspect --format '{{.CreatedAt}}' "${project}_postgres-data")" = "$pg_vol" ] || fail "resume recreated the PostgreSQL volume"
code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 "http://127.0.0.1:$((c_port + 3))/api/health/ready" || echo 000)"
[ "$code" = 200 ] || fail "stack C Foundry /api/health/ready returned $code"
code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 "http://127.0.0.1:$((c_port + 2))/health" || echo 000)"
[ "$code" = 200 ] || fail "stack C Edge admin /health returned $code"
before="$(ids "$project")"
run c-deploy-2 0 deploy --env dev --non-interactive
[ "$before" = "$(ids "$project")" ] || fail "a normal deploy after the repair changed container IDs"
run c-destroy 0 destroy --env dev --confirm dev --delete-data --non-interactive
[ -z "$(ids "$project")" ] || fail "stack C containers left after destroy"
t1="$(now)"
record 7 "stack C: resume after a released port collision on $c_port" "$c_result" "$(elapsed "$t0" "$t1")" \
  "first deploy exit 1 (port allocated; Edge networks after it: $edge_nets); resume exit 0; $c_repair; Edge on 1 network; PostgreSQL container and volume unchanged; Foundry ready 200; Edge admin /health 200; second deploy same container IDs; destroy clean"

finish
log "all scenarios passed (results: $results_file)"
