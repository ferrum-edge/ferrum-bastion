#!/usr/bin/env bash
# Real end-to-end test of the Bastion Kubernetes bundle on a throwaway kind cluster.
#
# It drives helm and kubectl directly (not the Bastion CLI, except for the last item) with the
# api-management values profiles plus the small overrides in tests/e2e/kubernetes/values/, and proves:
#   - every pod becomes Ready (Edge database mode with admin TLS, 2 replicas; Foundry trusted-proxy;
#     Nexus on PostgreSQL; evaluation PostgreSQL);
#   - `ferrum-edge health` inside an Edge pod, the admin API over verified TLS, and a request proxied
#     by both Edge replicas to a test backend;
#   - Foundry readiness and trusted-proxy authentication; Nexus /api/health and /api/health/edge;
#   - the admin NetworkPolicy blocks an unlisted pod;
#   - HTTP/3 (gateway-http3 profile, release ferrum-edge-h3): the non-root container binds 443, the
#     Service publishes TCP+UDP 443 == FERRUM_PROXY_HTTPS_PORT, the Alt-Svc header's port equals the
#     Service port, and a QUIC datagram sent to the Service UDP port gets a Version Negotiation reply;
#   - a no-change `helm upgrade` bumps the revision without restarting pods;
#   - `helm uninstall` removes everything except PersistentVolumeClaims;
#   - the standalone deploy.sh of `ferrum-bastion render` restores an Edge Deployment someone scaled
#     by hand (Helm 4 server-side apply needs --force-conflicts for that, issue #33).
#
# The proxy created through the admin API and the one in values/http3/ferrum-edge.yaml are TEST
# SCAFFOLDING ONLY: Bastion itself never writes gateway resources (ADR-0005).
#
# Secrets are generated here, never printed, never passed on a command line, and redacted from
# the evidence. Scratch output: tests/e2e/kubernetes/.work/ (git-ignored). CI evidence:
# tests/e2e/kubernetes/.work/evidence/. The kind cluster is always deleted on exit.
#
# Requirements: docker, kind, kubectl, helm (v3.14+ or v4), openssl, curl, cargo (or BASTION_BIN).
# Environment:
#   BASTION_BIN               ferrum-bastion binary (default: cargo build --release)
#   BASTION_E2E_NEXUS_IMAGE   local Nexus image (default ferrum-bastion/nexus:1.4.0-0cbc43c); when
#                             absent it is built with scripts/build-nexus-image.sh from the commit
#                             pinned in catalog/products/nexus.yaml (BASTION_E2E_BUILD_NEXUS=0
#                             disables the build)
#   BASTION_E2E_ADMIN_PORT    local port for the admin API port-forward (default 19443)
#   BASTION_E2E_KEEP_WORK=1   keep .work/pki, .work/rendered and .work/kubeconfig after the run
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
HERE="$ROOT/tests/e2e/kubernetes"
WORK="$HERE/.work"
EVIDENCE="$WORK/evidence"
PKI="$WORK/pki"
KCFG="$WORK/kubeconfig"
CLUSTER=bastion-e2e
CTX="kind-$CLUSTER"
NODE="$CLUSTER-control-plane"
NS=ferrum
BACKEND_NS=bastion-e2e-backend
SCALE_NS=bastion-e2e-scale
PROFILE="$ROOT/kubernetes/helm/values-profiles/api-management"
OVERRIDES="$HERE/values"
CHARTS="$ROOT/kubernetes/helm/charts"
# The current suite's vendored gateway chart (scripts/suite-release.py sync moves this path).
GATEWAY_CHART="$ROOT/kubernetes/helm/vendor/ferrum-gateway-v1.4.0"
ADMIN_PORT="${BASTION_E2E_ADMIN_PORT:-19443}"
# HTTP/3 release: gateway-http3 profile + values/http3 overrides (file mode, 1 replica).
H3_RELEASE=ferrum-edge-h3
H3_PROFILE="$ROOT/kubernetes/helm/values-profiles/gateway-http3/ferrum-edge.yaml"
H3_OVERRIDES="$HERE/values/http3/ferrum-edge.yaml"
H3_SVC="$H3_RELEASE-ferrum-gateway"

# kindest/node v1.36.1 (kind v0.32.0 default), pinned by digest. Kubernetes >= 1.29 is required by
# the gateway chart's preStop sleep action and by the bridge charts' kubeVersion.
KIND_NODE_IMAGE="kindest/node:v1.36.1@sha256:3489c7674813ba5d8b1a9977baea8a6e553784dab7b84759d1014dbd78f7ebd5"
# Pins from catalog/products/edge.yaml, catalog/products/foundry.yaml and the current suite's
# PostgreSQL (scripts/suite-release.py sync moves them).
EDGE_REPO=docker.io/ferrumedge/ferrum-edge
EDGE_DIGEST=sha256:94967df3c530313b8b5407debb1c3aafd16c72c265611a59d3aaad7854301973
FOUNDRY_REPO=docker.io/ferrumedge/ferrum-foundry
FOUNDRY_DIGEST=sha256:5d07d1a0facb942d0ed51781f0e815356f8e72f5aa36ff703085745de8815fe1
POSTGRES_REPO=docker.io/library/postgres
POSTGRES_DIGEST=sha256:e7642ac3e515e24afb33f63eb6a21f3326e4c0ae6110129f5ef206ee48502c93
NEXUS_IMAGE="${BASTION_E2E_NEXUS_IMAGE:-ferrum-bastion/nexus:1.4.0-0cbc43c}"
NEXUS_REPO=""
NEXUS_DIGEST=""

RELEASES="ferrum-postgres ferrum-edge ferrum-foundry ferrum-nexus $H3_RELEASE"
CLUSTER_CREATED=0
EVIDENCE_DONE=0
PF_PID=""
FAILURES=0
SECRET_VALUES=""   # newline-separated values to redact from evidence; never printed

log() { printf '[e2e %s] %s\n' "$(date -u +%H:%M:%S)" "$*"; }
die() { log "FATAL: $*"; exit 1; }

k() { kubectl --kubeconfig "$KCFG" --context "$CTX" --request-timeout=60s "$@"; }
h() { helm --kubeconfig "$KCFG" --kube-context "$CTX" "$@"; }

# ------------------------------------------------------------------------------------------------
# Timing and assertion bookkeeping (evidence/timings.tsv, evidence/assertions.tsv)
# ------------------------------------------------------------------------------------------------
PHASE=""
PHASE_START=0
RUN_START=$(date +%s)
phase() {
  phase_end
  PHASE=$1
  PHASE_START=$(date +%s)
  log "== phase: $PHASE"
}
phase_end() {
  if [ -n "$PHASE" ]; then
    printf '%s\t%s\n' "$PHASE" "$(( $(date +%s) - PHASE_START ))" >>"$EVIDENCE/timings.tsv"
    PHASE=""
  fi
}
pass() { printf 'PASS\t%s\t%s\n' "$1" "${2:-}" >>"$EVIDENCE/assertions.tsv"; log "PASS $1 ${2:-}"; }
fail() {
  FAILURES=$((FAILURES + 1))
  printf 'FAIL\t%s\t%s\n' "$1" "${2:-}" >>"$EVIDENCE/assertions.tsv"
  log "FAIL $1 ${2:-}"
}
note() { printf '%s\t%s\n' "$1" "$2" >>"$EVIDENCE/findings.tsv"; log "NOTE $1: $2"; }

# ------------------------------------------------------------------------------------------------
# Secrets: generated in-process, kept in shell variables, written only to the cluster via stdin.
# ------------------------------------------------------------------------------------------------
gen_secret() { openssl rand -hex 32; }   # 64 printable characters (>= 32 required everywhere)
remember_secret() { SECRET_VALUES="$SECRET_VALUES$1
"; }

# apply_secret NAME KEY VALUE [KEY VALUE ...]: the manifest is streamed to kubectl's stdin by bash
# builtins, so no value appears in any process argument list. `create`, not client-side `apply`:
# apply would copy every value into the kubectl.kubernetes.io/last-applied-configuration annotation.
apply_secret() {
  local name=$1 key val
  shift
  {
    printf 'apiVersion: v1\nkind: Secret\nmetadata:\n  name: %s\n  namespace: %s\n' "$name" "$NS"
    printf '  labels:\n    bastion.ferrumedge.com/e2e: "true"\ntype: Opaque\nstringData:\n'
    while [ $# -gt 0 ]; do
      key=$1 val=$2
      shift 2
      printf '  %s: "%s"\n' "$key" "$val"
    done
  } | k create -f - >/dev/null
}

redact_file() {
  local f=$1 content v
  [ -f "$f" ] || return 0
  content=$(cat "$f")
  while IFS= read -r v; do
    [ -n "$v" ] || continue
    content=${content//"$v"/[REDACTED]}
  done <<EOF
$SECRET_VALUES
EOF
  printf '%s\n' "$content" >"$f"
}

# HMAC-SHA256 (RFC 2104) from `openssl dgst -sha256`, so the key never reaches a command line.
# Keys up to 64 bytes (ours are 64 hex characters). Output: base64url without padding.
b64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }
hmac_sha256_b64url() {
  local key=$1 msg=$2 i c x ipad="" opad=""
  [ ${#key} -le 64 ] || die "HMAC key longer than one SHA-256 block is not supported"
  i=0
  while [ $i -lt 64 ]; do
    if [ $i -lt ${#key} ]; then printf -v c '%d' "'${key:$i:1}"; else c=0; fi
    printf -v x '\\x%02x' $((c ^ 0x36)); ipad="$ipad$x"
    printf -v x '\\x%02x' $((c ^ 0x5c)); opad="$opad$x"
    i=$((i + 1))
  done
  # shellcheck disable=SC2059 # the pads are \xHH escape sequences built above
  { printf "$opad"; { printf "$ipad"; printf '%s' "$msg"; } | openssl dgst -sha256 -binary; } \
    | openssl dgst -sha256 -binary | b64url
}

# Edge admin JWT (docs/admin_api.md:85-91): HS256 with iss, sub, exp, iat, nbf, jti and role.
mint_admin_jwt() {
  local now header payload signing
  now=$(date +%s)
  header=$(printf '{"alg":"HS256","typ":"JWT"}' | b64url)
  payload=$(printf '{"iss":"ferrum-edge","sub":"bastion-e2e","iat":%d,"nbf":%d,"exp":%d,"jti":"%s","role":"admin"}' \
    "$now" "$((now - 5))" "$((now + 300))" "$(openssl rand -hex 16)" | b64url)
  signing="$header.$payload"
  printf '%s.%s' "$signing" "$(hmac_sha256_b64url "$ADMIN_JWT_SECRET" "$signing")"
}

# ------------------------------------------------------------------------------------------------
# Images: load local copies into the kind node under their digest references.
# ------------------------------------------------------------------------------------------------
NODE_ARCH=""
# shellcheck source=tests/e2e/kubernetes/lib-images.sh
. "$HERE/lib-images.sh"

# ------------------------------------------------------------------------------------------------
# Evidence and cleanup
# ------------------------------------------------------------------------------------------------
collect_evidence() {
  local label=$1 pod c f rel
  [ "$CLUSTER_CREATED" = 1 ] || return 0
  k get nodes >/dev/null 2>&1 || return 0
  log "collecting evidence ($label)"
  mkdir -p "$EVIDENCE/logs"
  {
    echo "# kubectl get (namespace $NS, $label)"
    k get all,pvc,networkpolicy,poddisruptionbudget,serviceaccount,configmap -n "$NS" -o wide 2>&1
    echo
    echo "# Secrets (names and key counts only)"
    k get secrets -n "$NS" 2>&1
    echo
    echo "# Backend namespace"
    k get all -n "$BACKEND_NS" -o wide 2>&1 || true
    echo
    echo "# Hand-scaled redeploy namespace"
    k get all,configmap,lease -n "$SCALE_NS" -o wide 2>&1 || true
    k logs -n "$SCALE_NS" -l app.kubernetes.io/instance=ferrum-edge --prefix --tail=100 2>&1 || true
  } >"$EVIDENCE/resources-$label.txt"
  k get events -A --sort-by=.lastTimestamp >"$EVIDENCE/events-$label.txt" 2>&1 || true
  k get pods -n "$NS" -o jsonpath='{range .items[*]}{.metadata.name}{"\t"}{.metadata.uid}{"\t"}{range .status.containerStatuses[*]}{.name}={.image} ({.imageID}) restarts={.restartCount}; {end}{"\n"}{end}' \
    >"$EVIDENCE/pod-images-$label.txt" 2>&1 || true
  for rel in $RELEASES; do
    { h status "$rel" -n "$NS" 2>&1; echo; h history "$rel" -n "$NS" 2>&1; } >"$EVIDENCE/helm-$rel-$label.txt" || true
  done
  for pod in $(k get pods -n "$NS" -o jsonpath='{.items[*].metadata.name}' 2>/dev/null); do
    for c in $(k get pod "$pod" -n "$NS" -o jsonpath='{.spec.containers[*].name}' 2>/dev/null); do
      f="$EVIDENCE/logs/$label-$pod-$c.log"
      k logs "$pod" -c "$c" -n "$NS" --tail=400 >"$f" 2>&1 || true
      k logs "$pod" -c "$c" -n "$NS" --previous --tail=200 >"$f.previous" 2>/dev/null || rm -f "$f.previous"
    done
    k describe pod "$pod" -n "$NS" >"$EVIDENCE/logs/$label-$pod.describe.txt" 2>&1 || true
  done
  for f in "$EVIDENCE"/*.txt "$EVIDENCE"/logs/*; do redact_file "$f"; done
}

write_summary() {
  local rc=$1 total
  total=$(( $(date +%s) - RUN_START ))
  {
    echo "# Bastion kind e2e summary"
    echo
    echo "- result: $( [ "$rc" = 0 ] && echo PASS || echo FAIL ) (exit $rc, $FAILURES failed assertions)"
    echo "- date (UTC): $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "- total wall time: ${total}s"
    echo "- kind node image: $KIND_NODE_IMAGE"
    echo "- images: $EDGE_REPO@$EDGE_DIGEST, $FOUNDRY_REPO@$FOUNDRY_DIGEST, $POSTGRES_REPO@$POSTGRES_DIGEST, ${NEXUS_REPO:-?}@${NEXUS_DIGEST:-?}"
    echo
    echo "## Phase timings (seconds)"
    echo
    echo '| phase | seconds |'
    echo '|---|---|'
    [ -f "$EVIDENCE/timings.tsv" ] && awk -F'\t' '{printf "| %s | %s |\n", $1, $2}' "$EVIDENCE/timings.tsv"
    echo
    echo "## Assertions"
    echo
    [ -f "$EVIDENCE/assertions.tsv" ] && awk -F'\t' '{printf "- %s %s %s\n", $1, $2, $3}' "$EVIDENCE/assertions.tsv"
    echo
    echo "## Findings"
    echo
    [ -f "$EVIDENCE/findings.tsv" ] && awk -F'\t' '{printf "- %s: %s\n", $1, $2}' "$EVIDENCE/findings.tsv"
  } >"$EVIDENCE/summary.md"
  redact_file "$EVIDENCE/summary.md"
}

cleanup() {
  local rc=$?
  set +e
  [ "$FAILURES" -gt 0 ] && [ "$rc" = 0 ] && rc=1
  [ -n "$PF_PID" ] && kill "$PF_PID" 2>/dev/null
  phase_end
  if [ "$CLUSTER_CREATED" = 1 ]; then
    [ "$EVIDENCE_DONE" = 1 ] || collect_evidence failure
    PHASE="delete-cluster"; PHASE_START=$(date +%s)
    log "deleting kind cluster $CLUSTER"
    kind delete cluster --name "$CLUSTER" --kubeconfig "$KCFG" >/dev/null 2>&1 || log "WARNING: kind delete cluster failed"
    phase_end
  fi
  if [ "${BASTION_E2E_KEEP_WORK:-0}" != 1 ]; then rm -rf "$PKI" "$WORK/rendered" "$KCFG"; fi
  write_summary "$rc"
  log "evidence: $EVIDENCE (summary.md)"
  log "result: $( [ "$rc" = 0 ] && echo PASS || echo FAIL )"
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# ------------------------------------------------------------------------------------------------
# In-cluster probes (run inside the e2e client pod with the Foundry image's node)
# ------------------------------------------------------------------------------------------------
client_node() { k exec -n "$NS" bastion-e2e-client -- /nodejs/bin/node -e "$1" "${@:2}"; }

# GET URL with retries until the status matches; prints "<status> <body>". Optional 3rd argument
# "proxy-identity" adds the trusted-proxy headers (proof read from the pod's own environment).
JS_GET='
const [url, want, mode, tries] = process.argv.slice(1);
const headers = {};
if (mode === "proxy-identity") {
  headers["X-Ferrum-Auth-Secret"] = process.env.FOUNDRY_TRUSTED_PROXY_SECRET;
  headers["X-Forwarded-User"] = "e2e-user@example.test";
  headers["X-Ferrum-Role"] = "viewer";
  headers["X-Ferrum-Namespaces"] = "ferrum";
}
(async () => {
  let last = "no attempt";
  for (let i = 0; i < Number(tries || 1); i++) {
    try {
      const r = await fetch(url, { headers, signal: AbortSignal.timeout(5000) });
      const body = (await r.text()).slice(0, 2000);
      last = r.status + " " + body.replace(/\s+/g, " ");
      if (String(r.status) === want) { console.log(last); process.exit(0); }
    } catch (e) { last = "ERR " + (e.cause ? e.cause.code || e.cause.message : e.message); }
    await new Promise((s) => setTimeout(s, 2000));
  }
  console.log(last); process.exit(1);
})();'

# GET URL until HTTP 200 and the TOP-LEVEL JSON `status` equals WANT; prints a one-line digest.
JS_STATUS='
const [url, want, tries] = process.argv.slice(1);
(async () => {
  let last = "no attempt";
  for (let i = 0; i < Number(tries || 1); i++) {
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(5000) });
      let j = {};
      try { j = JSON.parse(await r.text()); } catch (e) { j = {}; }
      last = "http=" + r.status + " status=" + j.status + (j.reason ? " reason=" + j.reason : "") +
        (j.ready !== undefined ? " ready=" + j.ready : "") +
        (j.database ? " database=" + j.database.status : "") + (j.edge ? " edge=" + j.edge.status : "");
      if (r.status === 200 && j.status === want) { console.log(last); process.exit(0); }
    } catch (e) { last = "ERR " + (e.cause ? e.cause.code || e.cause.message : e.message); }
    await new Promise((s) => setTimeout(s, 2000));
  }
  console.log(last); process.exit(1);
})();'

# TCP connect test: prints "open" or "blocked:<reason>".
JS_TCP='
const net = require("net");
const [host, port] = process.argv.slice(1);
const s = net.connect({ host, port: Number(port) });
s.setTimeout(4000, () => { console.log("blocked:timeout"); s.destroy(); process.exit(0); });
s.on("connect", () => { console.log("open"); s.destroy(); process.exit(0); });
s.on("error", (e) => { console.log("blocked:" + e.code); process.exit(0); });'

# HTTPS GET verifying the server certificate against CA (PEM text; public material). Retries until
# HTTP 200; prints "status=<code> tls=<version> alt-svc=<header> body=<text>".
JS_HTTPS='
const https = require("https");
const [url, ca, tries] = process.argv.slice(1);
const once = () => new Promise((resolve) => {
  const req = https.get(url, { ca, timeout: 5000 }, (res) => {
    const tls = res.socket && res.socket.getProtocol ? res.socket.getProtocol() : "?";
    let body = "";
    res.setEncoding("utf8");
    res.on("data", (d) => { body += d; });
    res.on("end", () => resolve({ status: res.statusCode, tls, altSvc: res.headers["alt-svc"] || "", body }));
  });
  req.on("timeout", () => req.destroy(new Error("timeout")));
  req.on("error", (e) => resolve({ status: "ERR", tls: "-", altSvc: "", body: e.code || e.message }));
});
(async () => {
  let r;
  for (let i = 0; i < Number(tries || 1); i++) {
    r = await once();
    if (r.status === 200) break;
    await new Promise((s) => setTimeout(s, 2000));
  }
  console.log("status=" + r.status + " tls=" + r.tls + " alt-svc=" + r.altSvc + " body=" +
    String(r.body).slice(0, 200).replace(/\s+/g, " "));
  process.exit(r.status === 200 ? 0 : 1);
})();'

# QUIC reachability over UDP without an HTTP/3 client: a 1200-byte long-header packet with the
# reserved version 0x1a2a3a4a (RFC 9000 sections 15, 17.2) must be answered by any QUIC server with
# a Version Negotiation packet (RFC 9000 section 6.1) echoing our connection IDs and listing its
# versions. Exit 0 only when the reply lists QUIC v1 (00000001).
JS_QUIC_VN='
const dgram = require("dgram");
const crypto = require("crypto");
const [host, port, tries] = process.argv.slice(1);
const dcid = crypto.randomBytes(8), scid = crypto.randomBytes(8);
const pkt = Buffer.alloc(1200);
pkt[0] = 0xc0;
pkt.writeUInt32BE(0x1a2a3a4a, 1);
pkt[5] = 8; dcid.copy(pkt, 6);
pkt[14] = 8; scid.copy(pkt, 15);
const s = dgram.createSocket("udp4");
let sent = 0;
const send = () => { sent++; s.send(pkt, Number(port), host); };
s.on("message", (m, rinfo) => {
  if (m.length < 7 || !(m[0] & 0x80) || m.readUInt32BE(1) !== 0) return;
  const dl = m[5], d = m.subarray(6, 6 + dl), sl = m[6 + dl], sc = m.subarray(7 + dl, 7 + dl + sl);
  if (!d.equals(scid) || !sc.equals(dcid)) { console.log("version negotiation with wrong connection IDs"); process.exit(1); }
  const v = [];
  for (let o = 7 + dl + sl; o + 4 <= m.length; o += 4) v.push(m.readUInt32BE(o).toString(16).padStart(8, "0"));
  console.log("version negotiation from " + rinfo.address + ":" + rinfo.port + " after " + sent +
    " datagram(s), versions=" + v.join(","));
  process.exit(v.includes("00000001") ? 0 : 1);
});
s.on("error", (e) => { console.log("ERR " + e.code); process.exit(1); });
setInterval(() => {
  if (sent >= Number(tries || 5)) { console.log("no reply after " + sent + " datagram(s)"); process.exit(1); }
  send();
}, 1000);
send();'

# ================================================================================================
mkdir -p "$WORK"
rm -rf "$EVIDENCE" "$PKI" "$WORK/rendered"
mkdir -p "$EVIDENCE" "$PKI" "$WORK/rendered"
chmod 700 "$PKI"

phase preflight
for tool in docker kind kubectl helm openssl curl awk; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
if [ -z "${BASTION_BIN:-}" ]; then
  (cd "$ROOT" && cargo build --release --locked --quiet) || die "cargo build failed"
  BASTION_BIN="$ROOT/target/release/ferrum-bastion"
fi
[ -x "$BASTION_BIN" ] || die "no executable at $BASTION_BIN"
grep -q "$EDGE_DIGEST" "$PROFILE/ferrum-edge.yaml" || die "Edge digest drifted from $PROFILE/ferrum-edge.yaml"
grep -q "$FOUNDRY_DIGEST" "$PROFILE/ferrum-foundry.yaml" || die "Foundry digest drifted from the profile"
grep -q "$POSTGRES_DIGEST" "$PROFILE/ferrum-postgres.yaml" || die "PostgreSQL digest drifted from the profile"
grep -q "$EDGE_DIGEST" "$H3_PROFILE" || die "Edge digest drifted from $H3_PROFILE"
"$ROOT/scripts/verify-vendored-charts.sh" >/dev/null || die "vendored charts do not match UPSTREAM.md"
if in_lines "$CLUSTER" "$(kind get clusters 2>/dev/null)"; then
  die "a kind cluster named $CLUSTER already exists; delete it first (kind delete cluster --name $CLUSTER)"
fi
{
  echo "date_utc: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "host: $(uname -sm)"
  echo "kind: $(kind version 2>&1)"
  echo "kubectl: $(kubectl version --client 2>&1 | head -1)"
  echo "helm: $(helm version --short 2>&1)"
  echo "ferrum-bastion: $("$BASTION_BIN" --version 2>&1)"
  echo "docker: $(docker version --format '{{.Server.Version}}' 2>&1)"
  echo "openssl: $(openssl version 2>&1)"
  echo "kind_node_image: $KIND_NODE_IMAGE"
} >"$EVIDENCE/versions.txt"

phase create-cluster
CLUSTER_CREATED=1
kind create cluster --name "$CLUSTER" --image "$KIND_NODE_IMAGE" --kubeconfig "$KCFG" --wait 180s
echo "server: $(k version 2>/dev/null | grep -i server)" >>"$EVIDENCE/versions.txt"
k get nodes -o wide >>"$EVIDENCE/versions.txt"

phase load-images
case "$(docker exec "$NODE" uname -m)" in
  aarch64|arm64) NODE_ARCH=arm64 ;;
  x86_64|amd64) NODE_ARCH=amd64 ;;
  *) die "unsupported node architecture" ;;
esac
load_pinned ferrumedge/ferrum-edge:v1.4.0 "$EDGE_REPO" "$EDGE_DIGEST"
load_pinned ferrumedge/ferrum-foundry:v1.4.0 "$FOUNDRY_REPO" "$FOUNDRY_DIGEST"
load_pinned "$POSTGRES_REPO@$POSTGRES_DIGEST" "$POSTGRES_REPO" "$POSTGRES_DIGEST"
load_built "$NEXUS_IMAGE"

phase namespace-and-secrets
k apply -f "$ROOT/kubernetes/manifests/namespace.yaml" >/dev/null
k apply -f "$ROOT/kubernetes/manifests/networkpolicy-baseline.yaml" >/dev/null
PG_PASSWORD=$(gen_secret); remember_secret "$PG_PASSWORD"
ADMIN_JWT_SECRET=$(gen_secret); remember_secret "$ADMIN_JWT_SECRET"
CPDP_SECRET=$(gen_secret); remember_secret "$CPDP_SECRET"
HMAC_SECRET=$(gen_secret); remember_secret "$HMAC_SECRET"
METRICS_TOKEN=$(gen_secret); remember_secret "$METRICS_TOKEN"
TRUSTED_PROXY_SECRET=$(gen_secret); remember_secret "$TRUSTED_PROXY_SECRET"
NEXUS_SECRET_KEY=$(gen_secret); remember_secret "$NEXUS_SECRET_KEY"
NEXUS_BOOTSTRAP=$(gen_secret); remember_secret "$NEXUS_BOOTSTRAP"
PG_HOST="ferrum-postgres.$NS.svc"
apply_secret ferrum-postgres-credentials postgres-password "$PG_PASSWORD"
apply_secret ferrum-edge-credentials admin-jwt-secret "$ADMIN_JWT_SECRET" cp-dp-grpc-jwt-secret "$CPDP_SECRET" \
  basic-auth-hmac-secret "$HMAC_SECRET" metrics-bearer-token "$METRICS_TOKEN"
apply_secret ferrum-edge-db url "postgres://postgres:$PG_PASSWORD@$PG_HOST:5432/ferrum"
apply_secret ferrum-foundry-credentials jwt-secret "$ADMIN_JWT_SECRET" trusted-proxy-secret "$TRUSTED_PROXY_SECRET"
apply_secret ferrum-nexus-credentials secret-key "$NEXUS_SECRET_KEY" admin-jwt-secret "$ADMIN_JWT_SECRET" \
  bootstrap-token "$NEXUS_BOOTSTRAP"
apply_secret ferrum-nexus-db url "postgres://postgres:$PG_PASSWORD@$PG_HOST:5432/nexus"

# Admin TLS: private CA + server certificate whose SANs cover the admin Service DNS names,
# localhost and 127.0.0.1 (render contract 3.4).
ADMIN_SVC=ferrum-edge-ferrum-gateway-admin
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 \
  -subj "/CN=bastion-e2e admin CA" -keyout "$PKI/ca.key" -out "$PKI/ca.crt" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$ADMIN_SVC" \
  -keyout "$PKI/tls.key" -out "$PKI/tls.csr" 2>/dev/null
cat >"$PKI/server.ext" <<EOF
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:$ADMIN_SVC,DNS:$ADMIN_SVC.$NS,DNS:$ADMIN_SVC.$NS.svc,DNS:$ADMIN_SVC.$NS.svc.cluster.local,DNS:localhost,IP:127.0.0.1
EOF
openssl x509 -req -in "$PKI/tls.csr" -CA "$PKI/ca.crt" -CAkey "$PKI/ca.key" -CAcreateserial \
  -days 2 -extfile "$PKI/server.ext" -out "$PKI/tls.crt" 2>/dev/null
chmod 600 "$PKI"/*.key
k create secret generic ferrum-edge-admin-tls -n "$NS" --type=kubernetes.io/tls \
  --from-file=tls.crt="$PKI/tls.crt" --from-file=tls.key="$PKI/tls.key" --from-file=ca.crt="$PKI/ca.crt" >/dev/null
k label secret ferrum-edge-admin-tls -n "$NS" bastion.ferrumedge.com/e2e=true >/dev/null

# Frontend (proxy) TLS for the HTTP/3 release, from the same private CA. QUIC requires TLS 1.3 and
# Edge starts no HTTPS/QUIC listener without frontend TLS material (docs/http3.md:32-49).
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$H3_SVC" \
  -keyout "$PKI/frontend.key" -out "$PKI/frontend.csr" 2>/dev/null
cat >"$PKI/frontend.ext" <<EOF
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:$H3_SVC,DNS:$H3_SVC.$NS,DNS:$H3_SVC.$NS.svc,DNS:$H3_SVC.$NS.svc.cluster.local
EOF
openssl x509 -req -in "$PKI/frontend.csr" -CA "$PKI/ca.crt" -CAkey "$PKI/ca.key" -CAcreateserial \
  -days 2 -extfile "$PKI/frontend.ext" -out "$PKI/frontend.crt" 2>/dev/null
chmod 600 "$PKI"/*.key
k create secret tls ferrum-edge-frontend-tls -n "$NS" \
  --cert="$PKI/frontend.crt" --key="$PKI/frontend.key" >/dev/null
k label secret ferrum-edge-frontend-tls -n "$NS" bastion.ferrumedge.com/e2e=true >/dev/null

phase install-postgres
h install ferrum-postgres "$CHARTS/bastion-postgres" -n "$NS" \
  -f "$PROFILE/ferrum-postgres.yaml" -f "$OVERRIDES/ferrum-postgres.yaml" --wait --timeout 5m >/dev/null

phase install-edge
h install ferrum-edge "$GATEWAY_CHART" -n "$NS" \
  -f "$PROFILE/ferrum-edge.yaml" -f "$OVERRIDES/ferrum-edge.yaml" --wait --timeout 5m >/dev/null

phase install-foundry-nexus
NEXUS_SET="--set-string image.repository=$NEXUS_REPO --set-string image.digest=$NEXUS_DIGEST"
# shellcheck disable=SC2086 # NEXUS_SET is two flag/value pairs without spaces inside values
h install ferrum-nexus "$CHARTS/ferrum-nexus" -n "$NS" \
  -f "$PROFILE/ferrum-nexus.yaml" -f "$OVERRIDES/ferrum-nexus.yaml" $NEXUS_SET --wait --timeout 5m >/dev/null &
NEXUS_INSTALL_PID=$!
h install ferrum-foundry "$CHARTS/ferrum-foundry" -n "$NS" \
  -f "$PROFILE/ferrum-foundry.yaml" -f "$OVERRIDES/ferrum-foundry.yaml" --wait --timeout 5m >/dev/null \
  || die "ferrum-foundry install failed"
wait "$NEXUS_INSTALL_PID" || die "ferrum-nexus install failed"

phase test-fixtures
# Test backend (separate namespace) and an in-namespace client pod. Both use the pinned Foundry
# image only for its node binary; they are scaffolding, not part of any Bastion bundle.
k apply -f - >/dev/null <<EOF
apiVersion: v1
kind: Namespace
metadata:
  name: $BACKEND_NS
  labels:
    pod-security.kubernetes.io/enforce: restricted
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: backend
  namespace: $BACKEND_NS
spec:
  replicas: 1
  selector:
    matchLabels: {app.kubernetes.io/name: bastion-e2e-backend}
  template:
    metadata:
      labels: {app.kubernetes.io/name: bastion-e2e-backend}
    spec:
      automountServiceAccountToken: false
      terminationGracePeriodSeconds: 2
      securityContext:
        runAsNonRoot: true
        runAsUser: 65532
        seccompProfile: {type: RuntimeDefault}
      containers:
        - name: backend
          image: $FOUNDRY_REPO@$FOUNDRY_DIGEST
          imagePullPolicy: IfNotPresent
          command: ["/nodejs/bin/node", "-e", "require('http').createServer((q, s) => s.end('bastion-e2e-ok ' + q.url)).listen(8080)"]
          ports: [{name: http, containerPort: 8080}]
          readinessProbe: {tcpSocket: {port: http}, periodSeconds: 2}
          resources: {requests: {cpu: 10m, memory: 32Mi}, limits: {memory: 128Mi}}
          securityContext:
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities: {drop: [ALL]}
---
apiVersion: v1
kind: Service
metadata:
  name: backend
  namespace: $BACKEND_NS
spec:
  selector: {app.kubernetes.io/name: bastion-e2e-backend}
  ports: [{name: http, port: 8080, targetPort: http}]
---
apiVersion: v1
kind: Pod
metadata:
  name: bastion-e2e-client
  namespace: $NS
  labels: {app.kubernetes.io/name: bastion-e2e-client}
spec:
  automountServiceAccountToken: false
  terminationGracePeriodSeconds: 2
  securityContext:
    runAsNonRoot: true
    runAsUser: 65532
    seccompProfile: {type: RuntimeDefault}
  containers:
    - name: client
      image: $FOUNDRY_REPO@$FOUNDRY_DIGEST
      imagePullPolicy: IfNotPresent
      command: ["/nodejs/bin/node", "-e", "setInterval(() => {}, 1 << 30)"]
      env:
        # Plays the identity proxy in front of Foundry (trusted-proxy proof).
        - name: FOUNDRY_TRUSTED_PROXY_SECRET
          valueFrom: {secretKeyRef: {name: ferrum-foundry-credentials, key: trusted-proxy-secret}}
      resources: {requests: {cpu: 10m, memory: 32Mi}, limits: {memory: 128Mi}}
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities: {drop: [ALL]}
EOF
k rollout status deployment/backend -n "$BACKEND_NS" --timeout=180s >/dev/null
k wait --for=condition=Ready pod/bastion-e2e-client -n "$NS" --timeout=180s >/dev/null

phase install-edge-http3
# After the fixtures: the file-mode test proxy points at the e2e backend Service.
h install "$H3_RELEASE" "$GATEWAY_CHART" -n "$NS" \
  -f "$H3_PROFILE" -f "$H3_OVERRIDES" --wait --timeout 5m >/dev/null

# ================================================================================================
phase assert-ready
if k wait --for=condition=Ready pod --all -n "$NS" --timeout=300s >/dev/null 2>&1; then
  pass all-pods-ready "$(k get pods -n "$NS" --no-headers 2>/dev/null | awk '{printf "%s(%s) ", $1, $2}')"
else
  fail all-pods-ready "$(k get pods -n "$NS" --no-headers 2>/dev/null | awk '{printf "%s(%s,%s) ", $1, $2, $3}')"
fi
EDGE_PODS=$(k get pods -n "$NS" -l app.kubernetes.io/instance=ferrum-edge -o jsonpath='{.items[*].metadata.name}')
EDGE_READY=$(k get deployment ferrum-edge-ferrum-gateway -n "$NS" -o jsonpath='{.status.readyReplicas}')
if [ "$EDGE_READY" = 2 ]; then pass edge-two-replicas-ready "readyReplicas=$EDGE_READY"
else fail edge-two-replicas-ready "readyReplicas=${EDGE_READY:-0}"; fi
for img in "$EDGE_DIGEST" "$FOUNDRY_DIGEST" "$POSTGRES_DIGEST" "$NEXUS_DIGEST"; do
  if k get pods -n "$NS" -o jsonpath='{range .items[*]}{.spec.containers[*].image}{"\n"}{end}' | grep "@$img" >/dev/null; then
    pass "image-pinned-by-digest" "$img"
  else
    fail "image-pinned-by-digest" "$img not referenced by any pod"
  fi
done

phase assert-edge
EDGE_POD=${EDGE_PODS%% *}
# The chart's own probes (computed for adminHttp=0 + admin TLS) are recorded as evidence.
k get deployment ferrum-edge-ferrum-gateway -n "$NS" \
  -o jsonpath='{range .spec.template.spec.containers[0]}startup: {.startupProbe.exec.command}{"\n"}liveness: {.livenessProbe.exec.command}{"\n"}readiness: {.readinessProbe.exec.command}{"\n"}{end}' \
  >"$EVIDENCE/edge-probes.txt"
if out=$(k exec -n "$NS" "$EDGE_POD" -- /app/ferrum-edge health --tls --tls-no-verify --host 127.0.0.1 2>&1); then
  pass edge-cli-health "ferrum-edge health --tls --tls-no-verify --host 127.0.0.1: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-200)"
else
  fail edge-cli-health "$(printf '%s' "$out" | tr '\n' ' ' | cut -c1-300)"
fi
# Informational: the plain command and the verifying TLS variant (private CA, no --tls-ca option).
set +e
out=$(k exec -n "$NS" "$EDGE_POD" -- /app/ferrum-edge health 2>&1); rc=$?
note "ferrum-edge health (no flags)" "exit $rc: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-600)"
out=$(k exec -n "$NS" "$EDGE_POD" -- /app/ferrum-edge health --tls --host 127.0.0.1 2>&1); rc=$?
note "ferrum-edge health --tls (verifying, private CA)" "exit $rc: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-600)"
set -e

# Admin API through a port-forward, verifying the server certificate against the private CA
# (proves the localhost SAN). The port-forward enters the pod network namespace directly, so the
# admin NetworkPolicy does not apply to it.
k port-forward -n "$NS" "svc/$ADMIN_SVC" "$ADMIN_PORT:9443" >"$WORK/port-forward.log" 2>&1 &
PF_PID=$!
ADMIN="https://localhost:$ADMIN_PORT"
ok=0
for _ in $(seq 1 30); do
  if curl -fsS --max-time 5 --cacert "$PKI/ca.crt" "$ADMIN/health" >"$WORK/admin-health.json" 2>/dev/null; then ok=1; break; fi
  sleep 1
done
if [ "$ok" = 1 ]; then pass admin-tls-verified-health "$(cut -c1-200 "$WORK/admin-health.json")"
else fail admin-tls-verified-health "GET $ADMIN/health with --cacert failed"; fi

JWT=$(mint_admin_jwt); remember_secret "$JWT"
cat >"$WORK/proxy.json" <<EOF
{"listen_path": "/bastion-e2e", "backend_scheme": "http", "backend_host": "backend.$BACKEND_NS.svc.cluster.local", "backend_port": 8080, "auth_mode": "single"}
EOF
# Header values travel through curl's config on stdin, not argv.
code=$(printf 'header = "Authorization: Bearer %s"\nheader = "X-Ferrum-Namespace: %s"\n' "$JWT" "$NS" \
  | curl -sS -K - --max-time 10 --cacert "$PKI/ca.crt" -o "$WORK/proxy-response.json" -w '%{http_code}' \
    -H 'Content-Type: application/json' --data-binary @"$WORK/proxy.json" "$ADMIN/proxies" || true)
case "$code" in
  200|201) pass admin-create-test-proxy "HTTP $code (test scaffolding, not a Bastion feature)" ;;
  *) fail admin-create-test-proxy "HTTP $code: $(cut -c1-300 "$WORK/proxy-response.json" 2>/dev/null)" ;;
esac
code=$(printf 'header = "X-Ferrum-Namespace: %s"\n' "$NS" \
  | curl -sS -K - --max-time 10 --cacert "$PKI/ca.crt" -o /dev/null -w '%{http_code}' "$ADMIN/proxies" || true)
if [ "$code" = 401 ]; then pass admin-rejects-missing-jwt "HTTP 401"; else fail admin-rejects-missing-jwt "HTTP $code"; fi

PROXY_SVC_URL="http://ferrum-edge-ferrum-gateway.$NS.svc/bastion-e2e/hello"
if out=$(client_node "$JS_GET" "$PROXY_SVC_URL" 200 plain 30); then
  case "$out" in *bastion-e2e-ok*) pass proxied-request-service "$out" ;; *) fail proxied-request-service "$out" ;; esac
else
  fail proxied-request-service "$out"
fi
for pod in $EDGE_PODS; do
  ip=$(k get pod "$pod" -n "$NS" -o jsonpath='{.status.podIP}')
  if out=$(client_node "$JS_GET" "http://$ip:8000/bastion-e2e/replica" 200 plain 30); then
    case "$out" in *bastion-e2e-ok*) pass "proxied-request-replica" "$pod: $out" ;; *) fail proxied-request-replica "$pod: $out" ;; esac
  else
    fail proxied-request-replica "$pod: $out"
  fi
done
out=$(client_node "$JS_TCP" "$ADMIN_SVC.$NS.svc" 9443 2>&1 || true)
case "$out" in blocked:*) pass admin-networkpolicy-blocks-unlisted-pod "$out" ;; *) fail admin-networkpolicy-blocks-unlisted-pod "$out" ;; esac
out=$(client_node "$JS_TCP" "ferrum-edge-ferrum-gateway.$NS.svc" 80 2>&1 || true)
if [ "$out" = open ]; then pass proxy-port-open-to-client "$out"; else fail proxy-port-open-to-client "$out"; fi

phase assert-http3
# Rule: the UDP port clients are sent to (Alt-Svc) must be the Service's UDP port.
H3_SVC_PORTS=$(k get service "$H3_SVC" -n "$NS" -o jsonpath='{range .spec.ports[*]}{.name}={.protocol}/{.port} {end}')
H3_UDP=$(printf '%s' "$H3_SVC_PORTS" | tr ' ' '\n' | sed -n 's|^https-quic=UDP/||p')
H3_TCP=$(printf '%s' "$H3_SVC_PORTS" | tr ' ' '\n' | sed -n 's|^https=TCP/||p')
H3_ENV=$(k get deployment "$H3_SVC" -n "$NS" \
  -o jsonpath='{.spec.template.spec.containers[0].env[?(@.name=="FERRUM_PROXY_HTTPS_PORT")].value}')
if [ -n "$H3_UDP" ] && [ "$H3_UDP" = "$H3_TCP" ] && [ "$H3_UDP" = "$H3_ENV" ]; then
  pass http3-service-udp-port-equals-proxy-https-port "Service $H3_SVC_PORTS; FERRUM_PROXY_HTTPS_PORT=$H3_ENV"
else
  fail http3-service-udp-port-equals-proxy-https-port "Service $H3_SVC_PORTS; FERRUM_PROXY_HTTPS_PORT=${H3_ENV:-?}"
fi
H3_POD=$(k get pods -n "$NS" -l "app.kubernetes.io/instance=$H3_RELEASE" -o jsonpath='{.items[0].metadata.name}')
H3_POD_SC=$(k get pod "$H3_POD" -n "$NS" \
  -o jsonpath='runAsNonRoot={.spec.securityContext.runAsNonRoot} runAsUser={.spec.securityContext.runAsUser} sysctls={.spec.securityContext.sysctls} ready={.status.containerStatuses[0].ready} restarts={.status.containerStatuses[0].restartCount}')
case "$H3_POD_SC" in
  *runAsNonRoot=true*runAsUser=65532*ip_unprivileged_port_start*ready=true*) pass http3-nonroot-container-binds-443 "$H3_POD: $H3_POD_SC" ;;
  *) fail http3-nonroot-container-binds-443 "$H3_POD: $H3_POD_SC" ;;
esac
H3_URL="https://$H3_SVC.$NS.svc:$H3_TCP/bastion-e2e/h3"
if out=$(client_node "$JS_HTTPS" "$H3_URL" "$(cat "$PKI/ca.crt")" 30); then
  alt_port=$(printf '%s' "$out" | sed -n 's/.*alt-svc=h3=":\([0-9][0-9]*\)".*/\1/p')
  case "$out" in
    *bastion-e2e-ok*)
      if [ -n "$alt_port" ] && [ "$alt_port" = "$H3_UDP" ]; then
        pass http3-alt-svc-port-equals-service-port "Alt-Svc port $alt_port == Service UDP port $H3_UDP ($out)"
      else
        fail http3-alt-svc-port-equals-service-port "Alt-Svc port ${alt_port:-none} != Service UDP port ${H3_UDP:-none} ($out)"
      fi ;;
    *) fail http3-alt-svc-port-equals-service-port "$out" ;;
  esac
else
  fail http3-alt-svc-port-equals-service-port "$out"
fi
if out=$(client_node "$JS_QUIC_VN" "$H3_SVC.$NS.svc" "$H3_UDP" 10); then
  pass http3-quic-answers-on-service-udp-port "$out"
else
  fail http3-quic-answers-on-service-udp-port "$out"
fi

phase assert-foundry
FOUNDRY_URL="http://ferrum-foundry.$NS.svc"
if out=$(client_node "$JS_GET" "$FOUNDRY_URL/api/health/ready" 200 plain 30); then
  pass foundry-ready "$out"
else
  fail foundry-ready "$out"
fi
if out=$(client_node "$JS_GET" "$FOUNDRY_URL/api/auth/session" 401 plain 1); then
  pass foundry-session-without-proof-401 "$out"
else
  fail foundry-session-without-proof-401 "$out"
fi
if out=$(client_node "$JS_GET" "$FOUNDRY_URL/api/auth/session" 200 proxy-identity 5); then
  case "$out" in *e2e-user@example.test*) pass foundry-trusted-proxy-session "$(printf '%s' "$out" | cut -c1-160)" ;;
    *) fail foundry-trusted-proxy-session "$(printf '%s' "$out" | cut -c1-300)" ;; esac
else
  fail foundry-trusted-proxy-session "$(printf '%s' "$out" | cut -c1-300)"
fi

phase assert-nexus
NEXUS_URL="http://ferrum-nexus.$NS.svc"
# /api/health is 200 for `ok` and `degraded`; require the top-level status `ok` (database ok AND
# gateway reachable, ready and with verified backend egress).
if out=$(client_node "$JS_STATUS" "$NEXUS_URL/api/health" ok 20); then
  pass nexus-health-ok "$out"
else
  fail nexus-health-ok "$out"
fi
if out=$(client_node "$JS_STATUS" "$NEXUS_URL/api/health/edge" ok 20); then
  pass nexus-edge-reachable "$out"
else
  fail nexus-edge-reachable "$out"
fi

collect_evidence installed

# ================================================================================================
phase noop-upgrade
pod_state() {
  k get pods -n "$NS" -l "app.kubernetes.io/instance in (ferrum-postgres,ferrum-edge,ferrum-foundry,ferrum-nexus,$H3_RELEASE)" \
    -o jsonpath='{range .items[*]}{.metadata.name} {.metadata.uid} {range .status.containerStatuses[*]}{.restartCount}{","}{end}{"\n"}{end}' | sort
}
BEFORE=$(pod_state)
h upgrade ferrum-postgres "$CHARTS/bastion-postgres" -n "$NS" \
  -f "$PROFILE/ferrum-postgres.yaml" -f "$OVERRIDES/ferrum-postgres.yaml" --wait --timeout 5m >/dev/null
h upgrade ferrum-edge "$GATEWAY_CHART" -n "$NS" \
  -f "$PROFILE/ferrum-edge.yaml" -f "$OVERRIDES/ferrum-edge.yaml" --wait --timeout 5m >/dev/null
h upgrade "$H3_RELEASE" "$GATEWAY_CHART" -n "$NS" \
  -f "$H3_PROFILE" -f "$H3_OVERRIDES" --wait --timeout 5m >/dev/null
h upgrade ferrum-foundry "$CHARTS/ferrum-foundry" -n "$NS" \
  -f "$PROFILE/ferrum-foundry.yaml" -f "$OVERRIDES/ferrum-foundry.yaml" --wait --timeout 5m >/dev/null
# shellcheck disable=SC2086
h upgrade ferrum-nexus "$CHARTS/ferrum-nexus" -n "$NS" \
  -f "$PROFILE/ferrum-nexus.yaml" -f "$OVERRIDES/ferrum-nexus.yaml" $NEXUS_SET --wait --timeout 5m >/dev/null
sleep 15   # give any (unexpected) rollout time to start replacing pods
AFTER=$(pod_state)
for rel in $RELEASES; do
  rev=$(h history "$rel" -n "$NS" --max 1 -o json | grep -o '"revision":[0-9][0-9]*' | head -1 | cut -d: -f2 || true)
  if [ "$rev" = 2 ]; then pass upgrade-revision-bumped "$rel revision=$rev"
  else fail upgrade-revision-bumped "$rel revision=${rev:-?}"; fi
done
if [ "$BEFORE" = "$AFTER" ] && [ -n "$BEFORE" ]; then
  pass upgrade-no-pod-restarts "$(printf '%s\n' "$BEFORE" | wc -l | tr -d ' ') pods, same UIDs and restart counts"
else
  fail upgrade-no-pod-restarts "before=[$(printf '%s' "$BEFORE" | tr '\n' ';')] after=[$(printf '%s' "$AFTER" | tr '\n' ';')]"
fi
printf 'before:\n%s\nafter:\n%s\n' "$BEFORE" "$AFTER" >"$EVIDENCE/upgrade-pod-uids.txt"

# ================================================================================================
phase postgres-add-database
# Prove bastion-postgres reconciles newly added databases on an EXISTING PGDATA PVC via its
# startupProbe (same startup budget as PostgreSQL readiness, without dropping existing databases).
PG_PVC_UID_BEFORE=$(k get pvc data-ferrum-postgres-0 -n "$NS" -o jsonpath='{.metadata.uid}')
h upgrade ferrum-postgres "$CHARTS/bastion-postgres" -n "$NS" \
  -f "$PROFILE/ferrum-postgres.yaml" -f "$OVERRIDES/ferrum-postgres.yaml" \
  --set 'databases={ferrum,nexus,bastion_extra}' --wait --timeout 5m >/dev/null
PG_PVC_UID_AFTER=$(k get pvc data-ferrum-postgres-0 -n "$NS" -o jsonpath='{.metadata.uid}')
if [ -n "$PG_PVC_UID_BEFORE" ] && [ "$PG_PVC_UID_BEFORE" = "$PG_PVC_UID_AFTER" ]; then
  pass postgres-existing-pvc-preserved "PVC uid=$PG_PVC_UID_AFTER"
else
  fail postgres-existing-pvc-preserved "before=${PG_PVC_UID_BEFORE:-?} after=${PG_PVC_UID_AFTER:-?}"
fi
PG_DBS=$(k exec -n "$NS" pod/ferrum-postgres-0 -c postgres -- \
  psql -v ON_ERROR_STOP=1 -U postgres -d postgres -tAc \
  "SELECT datname FROM pg_database WHERE datname IN ('ferrum','nexus','bastion_extra') ORDER BY datname" \
  | tr '\n' ' ' | sed 's/ *$//')
if [ "$PG_DBS" = "bastion_extra ferrum nexus" ]; then
  pass postgres-reconciles-new-db-on-existing-pvc "databases=[$PG_DBS]"
else
  fail postgres-reconciles-new-db-on-existing-pvc "expected [bastion_extra ferrum nexus], got [${PG_DBS:-empty}]"
fi

# ================================================================================================
phase uninstall
k delete pod bastion-e2e-client -n "$NS" --wait=true --timeout=120s >/dev/null
k delete namespace "$BACKEND_NS" --wait=true --timeout=180s >/dev/null
for rel in ferrum-nexus ferrum-foundry "$H3_RELEASE" ferrum-edge ferrum-postgres; do
  h uninstall "$rel" -n "$NS" --wait --timeout 5m >/dev/null || fail helm-uninstall "$rel"
done
SEL="app.kubernetes.io/instance in (ferrum-postgres,ferrum-edge,ferrum-foundry,ferrum-nexus,$H3_RELEASE)"
k wait --for=delete pod -l "$SEL" -n "$NS" --timeout=180s >/dev/null 2>&1 || true
LEFT=$(k get deployments,statefulsets,replicasets,pods,services,configmaps,secrets,serviceaccounts,networkpolicies,poddisruptionbudgets,roles,rolebindings,ingresses,horizontalpodautoscalers,persistentvolumeclaims \
  -n "$NS" -l "$SEL" -o name 2>/dev/null | sort || true)
printf '%s\n' "$LEFT" >"$EVIDENCE/uninstall-leftovers.txt"
NON_PVC=$(printf '%s\n' "$LEFT" | grep -v '^persistentvolumeclaim/' | grep -v '^$' || true)
PVCS=$(printf '%s\n' "$LEFT" | grep '^persistentvolumeclaim/' || true)
REMAINING_RELEASES=$(h list -n "$NS" -q 2>&1 || true)
if [ -z "$REMAINING_RELEASES" ]; then pass helm-releases-gone "helm list empty"
else fail helm-releases-gone "$(printf '%s' "$REMAINING_RELEASES" | tr '\n' ' ')"; fi
if [ -z "$NON_PVC" ]; then pass uninstall-removes-all-but-pvcs "remaining: $(printf '%s' "$PVCS" | tr '\n' ' ')"
else fail uninstall-removes-all-but-pvcs "$(printf '%s' "$NON_PVC" | tr '\n' ' ')"; fi
if [ -n "$PVCS" ]; then pass pvcs-retained "$(printf '%s' "$PVCS" | tr '\n' ' ')"; else fail pvcs-retained "no PVC left"; fi
collect_evidence uninstalled

# ================================================================================================
phase redeploy-restores-scale
# `kubectl scale` takes .spec.replicas over from Helm. A release Helm 4 applied server-side then
# fails its next upgrade with a field conflict unless deploy.sh passes --force-conflicts (issue #33).
SCALE_STACK="$WORK/rendered/scale-stack"
SCALE_DEPLOY=ferrum-edge-ferrum-gateway
mkdir -p "$SCALE_STACK"
cp "$ROOT/examples/local-compose/gateway/resources.yaml" "$SCALE_STACK/resources.yaml"
cat >"$SCALE_STACK/ferrum-stack.yaml" <<EOF
apiVersion: bastion.ferrumedge.com/v1alpha1
kind: FerrumStack
metadata:
  name: scale
  organization: example
spec:
  suite: "2026.12.1"
  profile: gateway
  products:
    edge:
      replicas: 2
      configFile: resources.yaml
  environments:
    - name: dev
      targets:
        - name: kind
          type: kubernetes
          kubernetes:
            context: $CTX
            kubeconfig: $KCFG
            namespace: $SCALE_NS
            createNamespace: false   # the Secret below must exist before deploy.sh runs
            serviceType: ClusterIP
EOF
(cd "$SCALE_STACK" && "$BASTION_BIN" lock --non-interactive >/dev/null \
  && "$BASTION_BIN" render --env dev --out "$SCALE_STACK/rendered" --non-interactive >/dev/null) \
  || die "ferrum-bastion could not render the gateway stack"
k create namespace "$SCALE_NS" >/dev/null
k label namespace "$SCALE_NS" pod-security.kubernetes.io/enforce=restricted >/dev/null
NS="$SCALE_NS" apply_secret ferrum-edge-credentials admin-jwt-secret "$ADMIN_JWT_SECRET" \
  basic-auth-hmac-secret "$HMAC_SECRET"
# scale_deploy LOG: run the rendered deploy.sh as an operator without Bastion would.
scale_deploy() {
  local log="$EVIDENCE/logs/$1" rc=0
  FERRUM_EDGE_CONFIG_FILE="$SCALE_STACK/resources.yaml" HELM_TIMEOUT=5m \
    "$SCALE_STACK/rendered/scale/dev/kind/deploy.sh" >"$log" 2>&1 || rc=$?
  redact_file "$log"
  [ "$rc" = 0 ] || tail -20 "$log"
  return "$rc"
}
scale_replicas() {
  k get deployment "$SCALE_DEPLOY" -n "$SCALE_NS" -o jsonpath='{.spec.replicas}'
}
scale_deploy redeploy-scale-install.log || die "the rendered deploy.sh could not install the gateway stack"
RENDERED_REPLICAS=$(scale_replicas)
[ "$RENDERED_REPLICAS" -ge 2 ] || die "Edge renders $RENDERED_REPLICAS replicas; this scenario needs 2 or more"
k scale deployment "$SCALE_DEPLOY" -n "$SCALE_NS" --replicas=$((RENDERED_REPLICAS - 1)) >/dev/null
SCALED_REPLICAS=$(scale_replicas)
[ "$SCALED_REPLICAS" = $((RENDERED_REPLICAS - 1)) ] || die "kubectl scale left $SCALED_REPLICAS replicas"
if scale_deploy redeploy-scale-again.log; then
  pass redeploy-after-hand-scale-succeeds "deploy.sh exit 0 with Edge scaled $RENDERED_REPLICAS -> $SCALED_REPLICAS"
else
  fail redeploy-after-hand-scale-succeeds "deploy.sh failed (logs/redeploy-scale-again.log)"
fi
REPLICAS_AFTER=$(scale_replicas)
if [ "$REPLICAS_AFTER" = "$RENDERED_REPLICAS" ]; then
  pass redeploy-restores-hand-scaled-replicas "$RENDERED_REPLICAS -> $SCALED_REPLICAS -> $REPLICAS_AFTER"
else
  fail redeploy-restores-hand-scaled-replicas "spec.replicas=$REPLICAS_AFTER, rendered $RENDERED_REPLICAS"
fi
# Without this the scenario could pass on a client-side release, which never conflicts.
APPLY_METHOD=$(h get metadata ferrum-edge -n "$SCALE_NS" -o yaml | sed -n 's/^applyMethod: *//p' || true)
case "$(helm version --short)" in
  v3.*) note "hand-scaled redeploy" "Helm 3 has no server-side apply; --force-conflicts was not exercised" ;;
  *)
    if [ "$APPLY_METHOD" = ssa ]; then pass redeploy-release-is-server-side-applied "applyMethod: $APPLY_METHOD"
    else fail redeploy-release-is-server-side-applied "applyMethod: ${APPLY_METHOD:-none}, expected ssa"; fi ;;
esac
# With a failed assertion, cleanup collects the cluster state once more.
[ "$FAILURES" != 0 ] || EVIDENCE_DONE=1
phase_end

# The evidence directory is uploaded by CI: prove no generated secret value survived redaction.
leaks=0
for f in "$EVIDENCE"/* "$EVIDENCE"/logs/*; do
  [ -f "$f" ] || continue
  content=$(cat "$f")
  while IFS= read -r v; do
    [ -n "$v" ] || continue
    case "$content" in *"$v"*) leaks=$((leaks + 1)); log "secret value found in $(basename "$f")" ;; esac
  done <<EOF
$SECRET_VALUES
EOF
done
if [ "$leaks" = 0 ]; then pass evidence-free-of-secret-values "$(find "$EVIDENCE" -type f | wc -l | tr -d ' ') files checked"
else fail evidence-free-of-secret-values "$leaks occurrence(s)"; fi

[ "$FAILURES" = 0 ] || die "$FAILURES assertion(s) failed"
log "all assertions passed"
