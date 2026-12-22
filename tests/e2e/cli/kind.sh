#!/usr/bin/env bash
# Real end-to-end test of the ferrum-bastion CLI against a throwaway kind cluster. Every change to
# the cluster goes through the CLI (deploy, destroy); kubectl is used only to observe. Scenarios:
#   1. validate, lock, lock --check, plan; deploy Edge (database mode, admin TLS generated, HTTP/3 +
#      generated frontend TLS), Foundry (static auth, evaluation), Nexus (catalog-pinned build) and
#      the evaluation PostgreSQL into namespace `ferrum`; every pod Ready; verify ok; status lists
#      every Helm release as deployed
#   2. in-cluster checks: Edge Service publishes TCP+UDP 443 == FERRUM_PROXY_HTTPS_PORT; a QUIC
#      datagram to the Service UDP port gets a Version Negotiation reply listing v1; Edge admin API
#      answers over TLS verified with the generated CA
#   3. idempotency: a second deploy restarts no pod
#   4. drift: clean; a scaled-down Foundry Deployment is reported; deploy repairs it
#   5. secret hygiene: Kubernetes Secrets carry no last-applied-configuration annotation; no
#      generated secret value in CLI output, the lockfile, rendered files, run records or history
#   6. destroy: refused without --confirm (exit 5); with --confirm (no --delete-data) Helm releases,
#      managed Secrets and the Lease are gone and the PVCs are kept; then --delete-data removes PVCs
#      and the Bastion-created namespace
#
# Requirements: docker, kind, kubectl, helm, python3, cargo (or BASTION_BIN). The cluster is always
# deleted on exit. Environment:
#   BASTION_BIN              ferrum-bastion binary (default: cargo build --release)
#   BASTION_E2E_NEXUS_IMAGE  local Nexus image (default ferrum-bastion/nexus:1.0.0-40e21d0; built with
#                            scripts/build-nexus-image.sh when absent)
#   BASTION_E2E_RESULTS      results file (default tests/e2e/cli/RESULTS-kind.md; "-" disables)
#   BASTION_E2E_KEEP=1       keep tests/e2e/cli/.work/kind (throwaway secrets)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
HERE="$ROOT/tests/e2e/cli"
WORK="$HERE/.work/kind"
results_file="${BASTION_E2E_RESULTS:-$HERE/RESULTS-kind.md}"
CLUSTER=bastion-cli-e2e
CTX="kind-$CLUSTER"
NODE="$CLUSTER-control-plane"
NS=ferrum
KCFG="$WORK/kubeconfig"
# Same pins as tests/e2e/kubernetes/run.sh (kind v0.32.0 default node image).
KIND_NODE_IMAGE="kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5"
EDGE_REPO=docker.io/ferrumedge/ferrum-edge
FOUNDRY_REPO=docker.io/ferrumedge/ferrum-foundry
POSTGRES_REPO=docker.io/library/postgres
catalog_digest() { awk '/- variant: default/ { f = 1 } f && /digest:/ { print $2; exit }' "$1"; }
EDGE_DIGEST="$(catalog_digest "$ROOT/catalog/products/edge.yaml")"
FOUNDRY_DIGEST="$(catalog_digest "$ROOT/catalog/products/foundry.yaml")"
POSTGRES_DIGEST="$(awk '/- id: postgres/ { f = 1 } f && /reference:/ { sub(/.*@/, "", $2); print $2; exit }' "$ROOT/catalog/dependencies.yaml")"
NEXUS_IMAGE="${BASTION_E2E_NEXUS_IMAGE:-ferrum-bastion/nexus:1.0.0-40e21d0}"
NEXUS_REPO=""
NEXUS_DIGEST=""
NODE_ARCH=""

log() { printf '[e2e-cli-kind] %s\n' "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }
rows=()
overall=FAIL
record() { rows+=("| $1 | $2 | $3 | $4 | $5 |"); }
now() { if [ -n "${EPOCHREALTIME:-}" ]; then printf '%s' "${EPOCHREALTIME/,/.}"; else date +%s; fi; }
elapsed() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.1f", b - a }'; }
k() { kubectl --kubeconfig "$KCFG" --context "$CTX" "$@"; }

for tool in docker kind kubectl helm python3; do
  command -v "$tool" >/dev/null 2>&1 || { log "$tool is required"; exit 6; }
done
[[ "$EDGE_DIGEST" =~ ^sha256:[0-9a-f]{64}$ && "$FOUNDRY_DIGEST" =~ ^sha256:[0-9a-f]{64}$ && "$POSTGRES_DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]] \
  || die "could not read image digests from the catalog"
if kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
  die "a kind cluster named $CLUSTER already exists; delete it first (kind delete cluster --name $CLUSTER)"
fi
if [ -n "${BASTION_BIN:-}" ]; then
  bin="$BASTION_BIN"
else
  (cd "$ROOT" && cargo build --release --locked --quiet) || die "cargo build failed"
  bin="$ROOT/target/release/ferrum-bastion"
fi
[ -x "$bin" ] || die "no executable at $bin"

rm -rf "$WORK"
mkdir -p "$WORK/out" "$WORK/stack"
# shellcheck source=tests/e2e/kubernetes/lib-images.sh
. "$ROOT/tests/e2e/kubernetes/lib-images.sh"

finish() {
  local rc=$?
  [ "$rc" = 0 ] || overall=FAIL
  if [ "$rc" != 0 ] && k get ns "$NS" >/dev/null 2>&1; then
    k get pods,svc,pvc,secrets -n "$NS" -o wide >"$WORK/out/failure-state.txt" 2>&1 || true
    k get events -n "$NS" --sort-by=.lastTimestamp >>"$WORK/out/failure-state.txt" 2>&1 || true
    log "cluster state at failure: $WORK/out/failure-state.txt"
  fi
  kind delete cluster --name "$CLUSTER" --kubeconfig "$KCFG" >/dev/null 2>&1 || true
  if [ "$results_file" != "-" ]; then
    {
      echo "# CLI end-to-end results (kind)"
      echo
      echo "Written by \`tests/e2e/cli/kind.sh\` on every run (real measurements; never edited by hand)."
      echo "Every change to the cluster is made by the \`ferrum-bastion\` binary; kubectl only observes."
      echo
      echo "| Field | Value |"
      echo "|---|---|"
      echo "| Date (UTC) | $(date -u +%Y-%m-%dT%H:%M:%SZ) |"
      echo "| Overall | $overall |"
      echo "| Host | $(uname -sr) $(uname -m) |"
      echo "| kind | $(kind version 2>/dev/null) |"
      echo "| Node image | \`$KIND_NODE_IMAGE\` |"
      echo "| Helm | $(helm version --short 2>/dev/null) |"
      echo "| ferrum-bastion | $("$bin" --version 2>/dev/null) |"
      echo "| Bastion commit | $(source_commit) |"
      echo "| Suite / lock digest | ${lock_digest:-not reached} |"
      echo "| Nexus image | \`${NEXUS_REPO:-?}@${NEXUS_DIGEST:-?}\` (built from the catalog-pinned commit) |"
      echo
      echo "| # | Scenario | Result | Wall clock (s) | Checks |"
      echo "|---|---|---|---|---|"
      printf '%s\n' "${rows[@]}"
    } >"$results_file"
  fi
  [ "${BASTION_E2E_KEEP:-0}" = 1 ] || rm -rf "$WORK"
  exit "$rc"
}
trap finish EXIT
trap 'log "FAIL: command failed at line $LINENO"' ERR

# run <name> <expected exit> <args...>: run the CLI in the stack directory, capturing output.
run() {
  local name="$1" want="$2" rc=0
  shift 2
  (cd "$WORK/stack" && "$bin" "$@") >"$WORK/out/$name.out" 2>"$WORK/out/$name.err" || rc=$?
  if [ "$rc" != "$want" ]; then
    log "ferrum-bastion $* exited $rc (expected $want)"
    sed 's/^/  | /' "$WORK/out/$name.err" "$WORK/out/$name.out" | tail -60 >&2
    die "$name"
  fi
}
json_get() { python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(eval(sys.argv[2], {"d": d}))' "$@"; }
# The commit the binary was built from, marked "+local changes" when tracked files other than the
# results files differ from it.
source_commit() {
  local c
  c="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
  git -C "$ROOT" diff --quiet HEAD -- . ':(exclude)*RESULTS*.md' 2>/dev/null || c="$c +local changes"
  echo "$c"
}
pod_uids() { k get pods -n "$NS" -o jsonpath='{range .items[*]}{.metadata.name}={.metadata.uid}{"\n"}{end}' | grep -v '^bastion-cli-client' | sort; }

# ---- cluster and images ------------------------------------------------------------------------
t0="$(now)"
log "creating kind cluster $CLUSTER"
kind create cluster --name "$CLUSTER" --image "$KIND_NODE_IMAGE" --kubeconfig "$KCFG" --wait 180s >/dev/null 2>&1 \
  || die "kind create cluster failed"
case "$(docker exec "$NODE" uname -m)" in
  aarch64|arm64) NODE_ARCH=arm64 ;;
  x86_64|amd64) NODE_ARCH=amd64 ;;
  *) die "unsupported node architecture" ;;
esac
load_pinned "ferrumedge/ferrum-edge:v1.0.1" "$EDGE_REPO" "$EDGE_DIGEST"
load_pinned "ferrumedge/ferrum-foundry:v1.0.0" "$FOUNDRY_REPO" "$FOUNDRY_DIGEST"
load_pinned "$POSTGRES_REPO@$POSTGRES_DIGEST" "$POSTGRES_REPO" "$POSTGRES_DIGEST"
load_built "$NEXUS_IMAGE"
t_cluster="$(elapsed "$t0" "$(now)")"

# ---- stack -------------------------------------------------------------------------------------
cat >"$WORK/stack/ferrum-stack.yaml" <<EOF
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: kindcli
  organization: example
spec:
  suite: "2026.12.0"
  profile: api-management
  products:
    edge:
      http3: true
      frontendTls: {mode: generated}
      admin:
        tls: {mode: generated}
    foundry:
      authMode: static        # evaluation only; trusted-proxy needs an identity provider
      replicas: 1             # static auth is single-replica (BST-3099)
    nexus:
      publicUrl: http://portal.kindcli.test
      image: {reference: $NEXUS_REPO@$NEXUS_DIGEST}
  secrets:
    foundryBffToken: {generate: {}}   # static auth (evaluation)
  environments:
    - name: dev
      targets:
        - name: kind
          type: kubernetes
          kubernetes:
            context: $CTX
            kubeconfig: $KCFG
            namespace: $NS
            serviceType: ClusterIP
EOF

log "scenario 1: deploy"
t0="$(now)"
run validate 0 validate
run lock 0 lock
run lock-check 0 lock --check
run plan 0 plan --env dev -o json
[ "$(json_get "$WORK/out/plan.out" 'd["kind"]')" = Plan ] || die "plan kind"
lock_digest="$(grep -m1 '^  suite:' "$WORK/stack/ferrum-stack.yaml" | awk '{print $2}' | tr -d '"') / \`$(json_get "$WORK/out/plan.out" 'd["lockDigest"]')\`"
run deploy-1 0 deploy --env dev --non-interactive --timeout 900
k wait --for=condition=Ready pod --all -n "$NS" --timeout=300s >/dev/null || die "pods not Ready"
not_ready="$(k get pods -n "$NS" -o jsonpath='{range .items[*]}{.metadata.name}{" "}{.status.phase}{"\n"}{end}' | grep -v -E ' (Running|Succeeded)$' || true)"
[ -z "$not_ready" ] || die "pods not running: $not_ready"
releases="$(helm --kubeconfig "$KCFG" --kube-context "$CTX" list -n "$NS" -q | sort | tr '\n' ' ')"
run verify 0 verify --env dev -o json
[ "$(json_get "$WORK/out/verify.out" 'd["ok"]')" = True ] || die "verify not ok"
checks="$(json_get "$WORK/out/verify.out" '"; ".join(c["name"] + "=" + ("skipped" if c.get("skipped") else "ok" if c["ok"] else "FAIL") for c in d["checks"])')"
# The deployment record names the cluster by the uid of its kube-system namespace.
REC="$WORK/stack/.bastion/deployments/kindcli/dev/kind.json"
RENDERED="$WORK/stack/.bastion/deployed/kindcli/dev/kind"
cluster_uid="$(k get namespace kube-system -o jsonpath='{.metadata.uid}')"
[ -n "$cluster_uid" ] || die "cannot read the kube-system uid"
[ "$(json_get "$REC" 'd["kubernetes"].get("clusterUid", "")')" = "$cluster_uid" ] \
  || die "the deployment record does not name the cluster (kube-system uid $cluster_uid)"
run status 0 status --env dev -o json
status_releases="$(json_get "$WORK/out/status.out" '" ".join(sorted(r["name"] + "=" + r["status"] for t in d["targets"] for r in t.get("releases", [])))')"
[ "$(json_get "$WORK/out/status.out" '" ".join(sorted(r["name"] for t in d["targets"] for r in t.get("releases", []) if r["status"] == "deployed"))') " = "$releases" ] \
  || die "status does not list every release as deployed: $status_releases (helm: $releases)"
t1="$(now)"
record 1 "deploy through the CLI (Edge database + admin TLS + HTTP/3, Foundry, Nexus, PostgreSQL)" PASS "$(elapsed "$t0" "$t1")" \
  "cluster + image import ${t_cluster}s (not included); validate; lock; lock --check; plan -o json; deploy exit 0; all pods Ready; releases: $releases; verify ok: $checks; status: $status_releases; record clusterUid = kube-system uid"

log "scenario 2: in-cluster HTTP/3 and admin TLS"
t0="$(now)"
edge_svc="$(k get svc -n "$NS" -l app.kubernetes.io/instance=ferrum-edge -o jsonpath='{range .items[*]}{.metadata.name}{" "}{range .spec.ports[*]}{.port}/{.protocol},{end}{"\n"}{end}')"
proxy_svc="$(printf '%s\n' "$edge_svc" | awk '$2 ~ /443\/UDP/ { print $1; exit }')"
[ -n "$proxy_svc" ] || die "no Edge Service publishes 443/UDP: $edge_svc"
printf '%s\n' "$edge_svc" | grep "^$proxy_svc " | grep -q '443/TCP' || die "$proxy_svc does not publish 443/TCP"
https_port="$(k get deploy -n "$NS" -l app.kubernetes.io/instance=ferrum-edge -o jsonpath='{range .items[*].spec.template.spec.containers[*].env[?(@.name=="FERRUM_PROXY_HTTPS_PORT")]}{.value}{"\n"}{end}' | head -1)"
[ "$https_port" = 443 ] || die "FERRUM_PROXY_HTTPS_PORT is '$https_port', expected 443"
k apply -f - >/dev/null <<EOF
apiVersion: v1
kind: Pod
metadata:
  name: bastion-cli-client
  namespace: $NS
  labels: {app.kubernetes.io/name: bastion-cli-client}
spec:
  automountServiceAccountToken: false
  terminationGracePeriodSeconds: 1
  securityContext: {runAsNonRoot: true, runAsUser: 65532, seccompProfile: {type: RuntimeDefault}}
  containers:
    - name: client
      image: $FOUNDRY_REPO@$FOUNDRY_DIGEST
      imagePullPolicy: IfNotPresent
      command: ["/nodejs/bin/node", "-e", "setInterval(() => {}, 1 << 30)"]
      resources: {requests: {cpu: 10m, memory: 32Mi}, limits: {memory: 128Mi}}
      securityContext: {allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: {drop: [ALL]}}
EOF
k wait --for=condition=Ready pod/bastion-cli-client -n "$NS" --timeout=180s >/dev/null || die "client pod not Ready"
# RFC 9000 section 6: an unknown-version long-header packet is answered with Version Negotiation.
JS_QUIC_VN='
const dgram = require("dgram"), crypto = require("crypto");
const [host, port] = process.argv.slice(1);
const dcid = crypto.randomBytes(8), scid = crypto.randomBytes(8), pkt = Buffer.alloc(1200);
pkt[0] = 0xc0; pkt.writeUInt32BE(0x1a2a3a4a, 1); pkt[5] = 8; dcid.copy(pkt, 6); pkt[14] = 8; scid.copy(pkt, 15);
const s = dgram.createSocket("udp4"); let sent = 0;
s.on("message", (m) => {
  if (m.length < 7 || !(m[0] & 0x80) || m.readUInt32BE(1) !== 0) return;
  const dl = m[5], d = m.subarray(6, 6 + dl), sl = m[6 + dl], sc = m.subarray(7 + dl, 7 + dl + sl);
  if (!d.equals(scid) || !sc.equals(dcid)) { console.log("wrong connection IDs"); process.exit(1); }
  const v = []; for (let o = 7 + dl + sl; o + 4 <= m.length; o += 4) v.push(m.readUInt32BE(o).toString(16).padStart(8, "0"));
  console.log(v.join(",")); process.exit(v.includes("00000001") ? 0 : 1);
});
setInterval(() => { if (sent >= 10) { console.log("no reply"); process.exit(1); } sent++; s.send(pkt, Number(port), host); }, 1000);'
vn="$(k exec -n "$NS" bastion-cli-client -- /nodejs/bin/node -e "$JS_QUIC_VN" "$proxy_svc.$NS.svc" 443)" \
  || die "no QUIC Version Negotiation from $proxy_svc:443/udp ($vn)"
# Admin API over TLS, verified with the CA Bastion generated. The admin TLS Secret carries the CA
# certificate (ca.crt) and the server pair.
ca_secret=ferrum-edge-admin-tls
ca_keys="$(k get secret "$ca_secret" -n "$NS" -o jsonpath='{.data}' | python3 -c 'import json,sys; print(",".join(sorted(json.load(sys.stdin))))')"
[ "$ca_keys" = "ca.crt,tls.crt,tls.key" ] || die "$ca_secret keys are '$ca_keys', expected ca.crt,tls.crt,tls.key"
k get secret "$ca_secret" -n "$NS" -o 'jsonpath={.data.ca\.crt}' | base64 -d >"$WORK/admin-ca.crt"
grep -q 'BEGIN CERTIFICATE' "$WORK/admin-ca.crt" || die "$ca_secret ca.crt is not a certificate"
# Kubernetes targets: the generated CA signs once and its private key is discarded (cli/src/tls.rs
# returns no CA key), so nothing on disk or in the cluster can issue further certificates.
[ -z "$(find "$WORK/stack/.bastion" -name '*.key' -print -quit)" ] || die "TLS key material written under .bastion"
JS_TLS_HEALTH='
const https = require("https");
const [url, ca] = process.argv.slice(1);
const ca_pem = Buffer.from(ca, "base64").toString();
https.get(url, { ca: ca_pem }, (r) => { console.log(r.statusCode); process.exit(r.statusCode === 200 ? 0 : 1); })
  .on("error", (e) => { console.log("ERR " + e.code); process.exit(1); });'
# From a Foundry pod: the admin NetworkPolicy admits only Foundry and Nexus pods.
admin_svc="ferrum-edge-ferrum-gateway-admin"
foundry_deploy="$(k get deploy -n "$NS" -l app.kubernetes.io/instance=ferrum-foundry -o jsonpath='{.items[0].metadata.name}')"
admin_code="$(k exec -n "$NS" "deploy/$foundry_deploy" -- /nodejs/bin/node -e "$JS_TLS_HEALTH" \
  "https://$admin_svc.$NS.svc:9443/health" "$(base64 <"$WORK/admin-ca.crt" | tr -d '\n')")" \
  || die "admin /health over verified TLS failed: $admin_code"
k delete pod bastion-cli-client -n "$NS" --wait=true --timeout=60s >/dev/null
t1="$(now)"
record 2 "in-cluster HTTP/3 and admin TLS" PASS "$(elapsed "$t0" "$t1")" \
  "$proxy_svc publishes 443/TCP+UDP; FERRUM_PROXY_HTTPS_PORT=443; QUIC Version Negotiation from $proxy_svc:443/udp lists v1 ($vn); admin /health $admin_code from a Foundry pod over TLS verified with CA Secret $ca_secret (keys: $ca_keys; CA private key discarded after issuance, no key files under .bastion)"

log "scenario 3: idempotency"
t0="$(now)"
before="$(pod_uids)"
run deploy-2 0 deploy --env dev --non-interactive --timeout 900
after="$(pod_uids)"
[ "$before" = "$after" ] || { diff <(echo "$before") <(echo "$after") >&2 || true; die "second deploy restarted pods"; }
t1="$(now)"
record 3 "idempotency: second \`deploy\`" PASS "$(elapsed "$t0" "$t1")" "same pod UIDs before and after ($(printf '%s\n' "$before" | grep -c .) pods)"

log "scenario 4: drift"
t0="$(now)"
run drift-clean 0 drift --env dev --fail-on-drift -o json
foundry_deploy="$(k get deploy -n "$NS" -l app.kubernetes.io/instance=ferrum-foundry -o jsonpath='{.items[0].metadata.name}')"
k scale deploy "$foundry_deploy" -n "$NS" --replicas=0 >/dev/null
# Issue #33: Edge renders 2 replicas; 2 -> 1 by hand. With Helm 4 (server-side apply) the redeploy
# must force kubectl's ownership of .spec.replicas instead of failing with a conflict.
edge_deploy="$(k get deploy -n "$NS" -l app.kubernetes.io/instance=ferrum-edge -o jsonpath='{.items[0].metadata.name}')"
edge_replicas="$(k get deploy "$edge_deploy" -n "$NS" -o jsonpath='{.spec.replicas}')"
[ "$edge_replicas" -ge 2 ] || die "Edge renders $edge_replicas replicas; the drift scenario needs 2 or more"
k scale deploy "$edge_deploy" -n "$NS" --replicas=$((edge_replicas - 1)) >/dev/null
rc=0
(cd "$WORK/stack" && "$bin" drift --env dev --fail-on-drift -o json) >"$WORK/out/drift-dirty.out" 2>"$WORK/out/drift-dirty.err" || rc=$?
[ "$rc" != 0 ] || { cat "$WORK/out/drift-dirty.out" >&2; die "drift did not report the scaled-down Foundry"; }
drifted="$(json_get "$WORK/out/drift-dirty.out" '"; ".join(i["resource"] + ": " + i.get("detail", "") for i in d["items"] if i["status"] != "in-sync")')"
run deploy-3 0 deploy --env dev --non-interactive --timeout 900
run drift-repaired 0 drift --env dev --fail-on-drift -o json
edge_after="$(k get deploy "$edge_deploy" -n "$NS" -o jsonpath='{.spec.replicas}')"
[ "$edge_after" = "$edge_replicas" ] || die "redeploy left Edge at $edge_after replicas (rendered $edge_replicas)"
# Only a server-side applied release can conflict: under Helm 4 this scenario must have used one.
helm_version="$(helm version --short 2>/dev/null)"
helm --kubeconfig "$KCFG" --kube-context "$CTX" get metadata ferrum-edge -n "$NS" -o json >"$WORK/out/edge-metadata.json"
apply_method="$(json_get "$WORK/out/edge-metadata.json" 'd.get("applyMethod", "none")')"
case "$helm_version" in
  v3.*) ;;
  *) [ "$apply_method" = ssa ] || die "release ferrum-edge reports applyMethod $apply_method under Helm $helm_version, expected ssa" ;;
esac
t1="$(now)"
record 4 "drift: Foundry scaled to 0 and Edge $edge_replicas -> $((edge_replicas - 1)) by hand" PASS "$(elapsed "$t0" "$t1")" \
  "--fail-on-drift clean (exit 0); after scale: exit $rc, drifted: $drifted; deploy repairs (Helm $helm_version, applyMethod $apply_method); clean again"

log "scenario 5: secret hygiene"
t0="$(now)"
annotated="$(k get secrets -n "$NS" -o json | python3 -c '
import json, sys
d = json.load(sys.stdin)
print(" ".join(s["metadata"]["name"] for s in d["items"]
      if "kubectl.kubernetes.io/last-applied-configuration" in (s["metadata"].get("annotations") or {})))')"
[ -z "$annotated" ] || die "Secrets with last-applied-configuration (value copy): $annotated"
python3 - "$WORK/stack/.bastion/secrets/kindcli/dev" "$WORK/out" "$WORK/stack/ferrum-stack.lock" "$WORK/stack/.bastion" <<'PY' \
  || die "a secret value leaked (see above)"
import os, re, sys
store, outdir, lock, state = sys.argv[1:5]
values = set()
for name in os.listdir(store):
    text = open(os.path.join(store, name), encoding="utf-8", errors="replace").read()
    if name.endswith(".key"):
        body = "".join(l for l in text.splitlines() if l and not l.startswith("-----"))
        if len(body) >= 32:
            values.add(body[:48])
        continue
    for line in text.splitlines():
        m = re.match(r"^[A-Za-z_][A-Za-z0-9_]*=(.*)$", line)
        if m and len(m.group(1).strip()) >= 16:
            values.add(m.group(1).strip())
if len(values) < 5:
    print(f"only {len(values)} secret values in {store}; the scan would prove nothing"); sys.exit(1)
targets = [lock]
for root in (outdir, state):
    for d, _, files in os.walk(root):
        if not os.path.abspath(d).startswith(os.path.abspath(store)):
            targets += [os.path.join(d, f) for f in files]
leaks = sorted({t for t in targets for v in values if v in open(t, encoding="utf-8", errors="replace").read()})
for t in leaks:
    print("LEAK in", t)
print(f"scanned {len(targets)} files for {len(values)} secret values")
sys.exit(1 if leaks else 0)
PY
nsecrets="$(k get secrets -n "$NS" --no-headers | wc -l | tr -d ' ')"
t1="$(now)"
record 5 "secret hygiene" PASS "$(elapsed "$t0" "$t1")" \
  "$nsecrets Secrets, none with last-applied-configuration; no generated value in CLI output, lockfile, rendered files, run records or history"

log "scenario 6: managed PostgreSQL rotation guard and destroy"
t0="$(now)"
# Live check against bastion-postgres's default pg_hba.conf: rotating an externally sourced
# postgresPassword without updating the postgres role inside pod/ferrum-postgres-0 first MUST fail
# closed with BST-6113 (verifying password auth over the non-loopback pod IP with PGREQUIREAUTH,
# never bypassed by loopback trust), and MUST succeed once ALTER USER updates the role password.
STACK_FILE="$WORK/stack/ferrum-stack.yaml"
cp "$STACK_FILE" "$WORK/stack.orig.yaml"
cp "$WORK/stack/ferrum-stack.lock" "$WORK/stack.orig.lock"
orig_pg_b64="$(k get secret ferrum-postgres-credentials -n "$NS" -o jsonpath='{.data.postgres-password}')"
python3 - "$STACK_FILE" <<'PY'
import sys
p = sys.argv[1]
t = open(p, encoding="utf-8").read()
anchor = "  secrets:\n"
assert anchor in t
out = t.replace(anchor, anchor + "    postgresPassword: {env: BASTION_E2E_PG_PW}\n", 1)
open(p, "w", encoding="utf-8").write(out)
PY
run relock-pg-rot 0 lock
rc=0
(cd "$WORK/stack" && BASTION_E2E_PG_PW="wrong-pg-rot-val" "$bin" deploy --env dev --non-interactive --timeout 180 -o json) \
  >"$WORK/out/pg-rot-reject.out" 2>"$WORK/out/pg-rot-reject.err" || rc=$?
[ "$rc" != 0 ] || die "external postgresPassword rotation with wrong password unexpectedly succeeded"
grep -q "BST-6113" "$WORK/out/pg-rot-reject.out" "$WORK/out/pg-rot-reject.err" \
  || die "wrong postgresPassword rotation did not fail with BST-6113"
after_reject_pg_b64="$(k get secret ferrum-postgres-credentials -n "$NS" -o jsonpath='{.data.postgres-password}')"
[ "$after_reject_pg_b64" = "$orig_pg_b64" ] \
  || die "rejected postgresPassword rotation mutated ferrum-postgres-credentials"
printf "ALTER USER postgres WITH PASSWORD 'rotated-pg-val-ok';\n" \
  | k exec -i -n "$NS" pod/ferrum-postgres-0 -c postgres -- psql -U postgres -d postgres -v ON_ERROR_STOP=1 >/dev/null
BASTION_E2E_PG_PW="rotated-pg-val-ok" run deploy-pg-rot-ok 0 deploy --env dev --non-interactive --timeout 900
after_ok_pg="$(k get secret ferrum-postgres-credentials -n "$NS" -o jsonpath='{.data.postgres-password}' | base64 -d)"
[ "$after_ok_pg" = "rotated-pg-val-ok" ] \
  || die "authenticated postgresPassword rotation did not update ferrum-postgres-credentials"
mv "$WORK/stack.orig.yaml" "$STACK_FILE"
mv "$WORK/stack.orig.lock" "$WORK/stack/ferrum-stack.lock"

k get configmap ferrum-nexus-key-marker -n "$NS" -o jsonpath='{.metadata.labels.bastion\.ferrumedge\.com/ownership}' | grep -qx managed \
  || die "ferrum-nexus-key-marker ConfigMap missing or unowned after deploy"
k get configmap ferrum-nexus-key-marker -n "$NS" -o jsonpath='{.data.fingerprint}' | grep -q '^sha256:' \
  || die "ferrum-nexus-key-marker ConfigMap missing sha256 fingerprint after deploy"
k get configmap ferrum-bastion-target -n "$NS" -o jsonpath='{.metadata.labels.bastion\.ferrumedge\.com/ownership}' | grep -qx managed \
  || die "ferrum-bastion-target ConfigMap missing or unowned after deploy"
k get configmap ferrum-bastion-target -n "$NS" -o jsonpath='{.data.target}' | grep -qx kind \
  || die "ferrum-bastion-target ConfigMap missing target=kind after deploy"
run destroy-refused 5 destroy --env dev --non-interactive
[ -n "$(helm --kubeconfig "$KCFG" --kube-context "$CTX" list -n "$NS" -q)" ] || die "refused destroy removed releases"
pvcs_before="$(k get pvc -n "$NS" --no-headers 2>/dev/null | wc -l | tr -d ' ')"
run destroy-keep 0 destroy --env dev --confirm dev --non-interactive
left_rel="$(helm --kubeconfig "$KCFG" --kube-context "$CTX" list -n "$NS" -q --deployed --failed --pending --uninstalling)"
[ -z "$left_rel" ] || die "Helm releases left after destroy: $left_rel"
left_sec="$(k get secrets -n "$NS" --no-headers 2>/dev/null | awk '{print $1}' | grep -v '^sh\.helm\.' | tr '\n' ' ' || true)"
k get configmap ferrum-nexus-key-marker -n "$NS" -o jsonpath='{.metadata.labels.bastion\.ferrumedge\.com/ownership}' | grep -qx managed \
  || die "data-keeping destroy removed or unowned ferrum-nexus-key-marker ConfigMap"
k get configmap ferrum-bastion-target -n "$NS" -o jsonpath='{.metadata.labels.bastion\.ferrumedge\.com/ownership}' | grep -qx managed \
  || die "data-keeping destroy removed or unowned ferrum-bastion-target ConfigMap"
k get configmap ferrum-bastion-target -n "$NS" -o jsonpath='{.data.target}' | grep -qx kind \
  || die "data-keeping destroy altered ferrum-bastion-target target binding"
left_lease="$(k get lease -n "$NS" --no-headers 2>/dev/null | wc -l | tr -d ' ')"
pvcs_after="$(k get pvc -n "$NS" --no-headers 2>/dev/null | wc -l | tr -d ' ')"
[ "$pvcs_after" = "$pvcs_before" ] || die "destroy without --delete-data removed PVCs ($pvcs_before -> $pvcs_after)"
[ "$left_lease" = 0 ] || die "deploy Lease left after destroy"
# The record of the kept data stays (marked dataKeptBy); the deployed render goes.
[ -n "$(json_get "$REC" 'd.get("dataKeptBy", "")')" ] || die "a data-keeping destroy dropped or did not mark the deployment record"
[ ! -e "$RENDERED" ] || die "the deployed render is left after destroy: $RENDERED"
# Verify explicit --delete-data removal of marker, credentials, and PVCs while the namespace
# stays Active (createNamespace: false), proving Bastion deletes them directly rather than
# relying on namespace cascade garbage collection.
STACK_FILE="$WORK/stack/ferrum-stack.yaml"
cp "$STACK_FILE" "$WORK/stack.create-ns-true.yaml"
cp "$WORK/stack/ferrum-stack.lock" "$WORK/stack.create-ns-true.lock"
python3 - "$STACK_FILE" <<'PY'
import sys
p = sys.argv[1]
t = open(p, encoding="utf-8").read()
out = t.replace("            namespace: ", "            createNamespace: false\n            namespace: ", 1)
assert out != t
open(p, "w", encoding="utf-8").write(out)
PY
run relock-keep-ns 0 lock
run destroy-data-keep-ns 0 destroy --env dev --confirm dev --delete-data --non-interactive
[ ! -e "$REC" ] || die "the deployment record is left after destroy --delete-data (createNamespace: false)"
ns_keep_phase="$(k get ns "$NS" -o jsonpath='{.status.phase}' 2>/dev/null || echo gone)"
[ "$ns_keep_phase" = Active ] || die "namespace $NS did not remain Active with createNamespace: false ($ns_keep_phase)"
! k get configmap ferrum-nexus-key-marker -n "$NS" >/dev/null 2>&1 \
  || die "destroy --delete-data left ferrum-nexus-key-marker ConfigMap in surviving namespace"
! k get configmap ferrum-bastion-target -n "$NS" >/dev/null 2>&1 \
  || die "destroy --delete-data left ferrum-bastion-target ConfigMap in surviving namespace"
! k get secret ferrum-nexus-credentials -n "$NS" >/dev/null 2>&1 \
  || die "destroy --delete-data left ferrum-nexus-credentials Secret in surviving namespace"
! k get secret ferrum-postgres-credentials -n "$NS" >/dev/null 2>&1 \
  || die "destroy --delete-data left ferrum-postgres-credentials Secret in surviving namespace"
pvcs_keep_ns="$(k get pvc -n "$NS" --no-headers 2>/dev/null | wc -l | tr -d ' ')"
[ "$pvcs_keep_ns" = 0 ] || die "PVCs left in surviving namespace after --delete-data: $pvcs_keep_ns"
# Restore createNamespace: true, redeploy into the owned namespace, and verify full --delete-data
# also removes the Bastion-created namespace.
mv "$WORK/stack.create-ns-true.yaml" "$STACK_FILE"
mv "$WORK/stack.create-ns-true.lock" "$WORK/stack/ferrum-stack.lock"
run redeploy-for-ns-delete 0 deploy --env dev --non-interactive --timeout 900
run destroy-data 0 destroy --env dev --confirm dev --delete-data --non-interactive
[ ! -e "$REC" ] || die "the deployment record is left after destroy --delete-data"
pvcs_final="$(k get pvc -n "$NS" --no-headers 2>/dev/null | wc -l | tr -d ' ')"
ns_phase="$(k get ns "$NS" -o jsonpath='{.status.phase}' 2>/dev/null || echo gone)"
t1="$(now)"
[ "$pvcs_final" = 0 ] || die "PVCs left after --delete-data: $pvcs_final"
case "$ns_phase" in gone|Terminating) ;; *) die "Bastion-created namespace $NS still $ns_phase after --delete-data" ;; esac
record 6 "managed PostgreSQL rotation guard and destroy" PASS "$(elapsed "$t0" "$t1")" \
  "wrong external postgresPassword refused with BST-6113 (Secret unchanged) and post-ALTER USER rotation applied cleanly against live bastion-postgres; no --confirm: exit 5, releases kept; --confirm: no Helm releases, Secrets left: [${left_sec% }], marker ConfigMap ferrum-nexus-key-marker ownership=managed + sha256 fingerprint and target binding ConfigMap ferrum-bastion-target (target=kind) verified after deploy and kept after data-keeping destroy, Lease removed, PVCs kept ($pvcs_before), record kept with dataKeptBy, render removed; --delete-data (createNamespace: false): namespace Active with marker, target binding, credentials Secrets, and PVCs explicitly deleted; --delete-data (createNamespace: true): PVCs 0, record removed, namespace $ns_phase"

overall=PASS
log "all scenarios passed (results: $results_file)"
