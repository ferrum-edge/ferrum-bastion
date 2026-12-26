#!/usr/bin/env bash
# Static checks for the Kubernetes bundle (no cluster needed):
#   1. vendored charts are byte-identical to UPSTREAM.md;
#   2. `helm lint --strict` on every bridge chart (each ci/*.yaml) and the vendored gateway chart;
#   3. `helm template` for every values profile (+ the kind e2e overrides and every CLI golden
#      values file) -> kubeconform -strict,
#      and the HTTP/3 port rule on every render that publishes a QUIC (UDP) Service port;
#   4. negative renders: unsafe or unbootable values must be refused, and HTTP/3 port mismatches
#      must be flagged;
#   5. kustomize base is current and every overlay builds -> kubeconform;
#   6. kubernetes/manifests and gitops examples -> kubeconform; Argo CD destinations are one per
#      environment and admitted by the AppProject (check-gitops-destinations.py, needs PyYAML); the
#      sample ResourceQuota admits the api-management Services, NodePorts of LoadBalancers included.
# CRDs (ServiceMonitor, HTTPRoute, ExternalSecret, Argo CD, Flux, ...) are validated against the
# datreeio CRDs-catalog schemas; nothing is skipped with -ignore-missing-schemas.
# A successful render is NOT a deployment test (tests/e2e/kubernetes/run.sh is).
#
# Requirements: helm, kubeconform, kubectl (kustomize), python3 with PyYAML (PYTHON overrides the
# interpreter). Network access for the first kubeconform
# run (schemas are cached in tests/e2e/kubernetes/.work/static/kubeconform-cache).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
K8S="$ROOT/kubernetes"
# The current suite's vendored gateway chart (scripts/suite-release.py sync moves this path).
GATEWAY="$ROOT/kubernetes/helm/vendor/ferrum-gateway-v1.4.0"
OUT="$ROOT/tests/e2e/kubernetes/.work/static"
KUBE_VERSION=1.30.0
CRD_SCHEMAS='https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'
# Placeholder for profiles that require the customer's own Nexus image digest (Nexus publishes none).
PLACEHOLDER_DIGEST="sha256:$(printf '0%.0s' $(seq 1 64))"

FAILURES=0
CHECKS=0
ok() { CHECKS=$((CHECKS + 1)); printf 'ok    %s\n' "$*"; }
bad() { CHECKS=$((CHECKS + 1)); FAILURES=$((FAILURES + 1)); printf 'FAIL  %s\n' "$*"; }

for tool in helm kubeconform kubectl; do
  command -v "$tool" >/dev/null 2>&1 || { echo "static: $tool is required" >&2; exit 1; }
done
rm -rf "$OUT/rendered"
mkdir -p "$OUT/rendered" "$OUT/kubeconform-cache"

kubeconform_dir() {   # kubeconform_dir LABEL PATH...
  local label=$1
  shift
  if kubeconform -strict -summary -kubernetes-version "$KUBE_VERSION" \
      -cache "$OUT/kubeconform-cache" -schema-location default -schema-location "$CRD_SCHEMAS" \
      "$@" >"$OUT/kubeconform-$label.log" 2>&1; then
    ok "kubeconform $label: $(tail -1 "$OUT/kubeconform-$label.log")"
  else
    bad "kubeconform $label (see $OUT/kubeconform-$label.log)"
    sed 's/^/      /' "$OUT/kubeconform-$label.log" | head -20
  fi
}

# 1. Vendored charts ------------------------------------------------------------------------------
if "$ROOT/scripts/verify-vendored-charts.sh" >"$OUT/verify-vendored.log" 2>&1; then
  ok "vendored charts match UPSTREAM.md"
else
  bad "vendored charts differ from UPSTREAM.md (see $OUT/verify-vendored.log)"
fi

# 2. helm lint --------------------------------------------------------------------------------------
for chart in "$K8S"/helm/charts/*/; do
  name=$(basename "$chart")
  for values in "$chart"ci/*.yaml; do
    if helm lint --strict "$chart" -f "$values" --kube-version "$KUBE_VERSION" >"$OUT/lint-$name-$(basename "$values" .yaml).log" 2>&1; then
      ok "helm lint --strict $name ($(basename "$values"))"
    else
      bad "helm lint --strict $name ($(basename "$values"))"
      sed 's/^/      /' "$OUT/lint-$name-$(basename "$values" .yaml).log" | tail -10
    fi
  done
done
if helm lint --strict "$GATEWAY" >"$OUT/lint-ferrum-gateway.log" 2>&1; then
  ok "helm lint --strict vendor/ferrum-gateway (default values)"
else
  bad "helm lint --strict vendor/ferrum-gateway"
fi

# 3. Profiles -> helm template -> kubeconform -------------------------------------------------------
chart_for() {
  case "$1" in
    ferrum-edge|ferrum-cp|ferrum-dp) echo "$GATEWAY" ;;
    ferrum-foundry) echo "$K8S/helm/charts/ferrum-foundry" ;;
    ferrum-nexus) echo "$K8S/helm/charts/ferrum-nexus" ;;
    ferrum-postgres) echo "$K8S/helm/charts/bastion-postgres" ;;
    *) return 1 ;;
  esac
}
render() {   # render LABEL RELEASE VALUES...
  local label=$1 release=$2 chart extra=""
  shift 2
  chart=$(chart_for "$release") || { bad "$label: no chart mapping for release $release"; return; }
  if [ "$release" = ferrum-nexus ] && grep -q '^  digest: ""' "$1"; then
    extra="--set-string image.digest=$PLACEHOLDER_DIGEST"
  fi
  local args=()
  local f
  for f in "$@"; do args+=(-f "$f"); done
  # shellcheck disable=SC2086 # $extra is empty or one flag/value pair
  if helm template "$release" "$chart" --namespace ferrum --kube-version "$KUBE_VERSION" "${args[@]}" $extra \
      >"$OUT/rendered/$label.yaml" 2>"$OUT/rendered/$label.err"; then
    ok "helm template $label"
  else
    bad "helm template $label: $(head -3 "$OUT/rendered/$label.err")"
    rm -f "$OUT/rendered/$label.yaml"
  fi
}
for profile in "$K8S"/helm/values-profiles/*/; do
  p=$(basename "$profile")
  for values in "$profile"*.yaml; do
    release=$(basename "$values" .yaml)
    render "$p-$release" "$release" "$values"
  done
done
E2E="$ROOT/tests/e2e/kubernetes/values"
for values in "$E2E"/*.yaml; do
  release=$(basename "$values" .yaml)
  render "e2e-$release" "$release" "$K8S/helm/values-profiles/api-management/$release.yaml" "$values"
done
render e2e-http3-ferrum-edge ferrum-edge "$K8S/helm/values-profiles/gateway-http3/ferrum-edge.yaml" \
  "$E2E/http3/ferrum-edge.yaml"
# What the CLI generates must render too: every golden values file (cli/tests/golden, written by
# `ferrum-bastion render`) through the chart its release uses. A values file the chart refuses
# would fail `helm upgrade` at deploy time.
for values in "$ROOT"/cli/tests/golden/*/*/*/values/*.yaml; do
  release=$(basename "$values" .yaml)
  label="golden-$(printf '%s' "${values#"$ROOT"/cli/tests/golden/}" | tr '/' '-')"
  render "${label%.yaml}" "$release" "$values"
done
kubeconform_dir profiles "$OUT/rendered"

# 3b. HTTP/3 port rule. Edge advertises `Alt-Svc: h3=":<FERRUM_PROXY_HTTPS_PORT>"` (ferrum-edge
# v1.0.1 docs/http3.md:44-49), so the Service UDP port clients are sent to MUST equal
# FERRUM_PROXY_HTTPS_PORT. With the vendored chart that means service.httpsPort == ports.proxyHttps.
# Prints "none" (no UDP https-quic port), "ok <port>" or "mismatch <ports>".
h3_port_rule() {   # h3_port_rule RENDERED-FILE
  awk '
    /^---/ { kind = "" }
    /^kind: / { kind = $2 }
    kind == "Service" && prev ~ /- name: https-quic$/ && $1 == "port:" { udp = $2 }
    kind == "Service" && prev ~ /- name: https$/ && $1 == "port:" { tcp = $2 }
    prev ~ /- name: proxy-h3-udp$/ && $1 == "containerPort:" { cport = $2 }
    prev ~ /- name: FERRUM_PROXY_HTTPS_PORT$/ && $1 == "value:" { env = $2; gsub(/"/, "", env) }
    { prev = $0 }
    END {
      if (udp == "") { print "none"; exit }
      if (udp == tcp && udp == cport && udp == env) { print "ok " udp; exit }
      printf "mismatch Service-UDP=%s Service-TCP=%s containerPort=%s FERRUM_PROXY_HTTPS_PORT=%s\n", udp, tcp, cport, env
    }' "$1"
}
H3_RENDERS=0
for f in "$OUT"/rendered/*.yaml; do
  verdict=$(h3_port_rule "$f")
  case "$verdict" in
    none) ;;
    ok*) H3_RENDERS=$((H3_RENDERS + 1)); ok "HTTP/3 port rule $(basename "$f" .yaml): Service UDP == FERRUM_PROXY_HTTPS_PORT (${verdict#ok })" ;;
    *) bad "HTTP/3 port rule $(basename "$f" .yaml): $verdict" ;;
  esac
done
for label in gateway-http3-ferrum-edge e2e-http3-ferrum-edge; do
  if [ -f "$OUT/rendered/$label.yaml" ] && [ "$(h3_port_rule "$OUT/rendered/$label.yaml")" != none ]; then
    ok "$label publishes a UDP (QUIC) Service port"
  else
    bad "$label publishes no UDP (QUIC) Service port (HTTP/3 or frontend TLS missing?)"
  fi
done

# 3c. Optional keys stay optional: NEXUS_BOOTSTRAP_TOKEN is optional upstream (ferrum-nexus@v1.0.0
# server/src/config/index.ts:643) and Bastion writes the key only with spec.secrets.nexusBootstrapToken,
# so the bridge chart's secretKeyRef must not block pod start when the key is absent.
if helm template ferrum-nexus "$K8S/helm/charts/ferrum-nexus" -f "$K8S/helm/charts/ferrum-nexus/ci/postgres-values.yaml" \
    --namespace ferrum --kube-version "$KUBE_VERSION" 2>/dev/null \
    | grep -A5 -- '- name: NEXUS_BOOTSTRAP_TOKEN$' | grep -q 'optional: true'; then
  ok "ferrum-nexus: the bootstrap-token secretKeyRef is optional"
else
  bad "ferrum-nexus: the bootstrap-token secretKeyRef is not optional (pods fail without the key)"
fi

# 3d. Foundry's fixed identity headers reach oauth2-proxy as plain values (#12): oauth2-proxy v7 does
# not base64-decode secretSource.value, so fixed values come from env (fromEnv). The sign-in itself is
# covered by tests/integration/foundry-oidc/run.sh.
foundry_identity="$OUT/rendered-foundry-identity.yaml"
if helm template t "$K8S/helm/charts/ferrum-foundry" -f "$K8S/helm/charts/ferrum-foundry/ci/oauth2-sidecar-values.yaml" \
    --namespace ferrum --kube-version "$KUBE_VERSION" >"$foundry_identity" 2>/dev/null \
    && ! grep -A1 -- '- secretSource:' "$foundry_identity" | grep -q 'value:' \
    && grep -A1 -- '- name: FOUNDRY_IDENTITY_ROLE$' "$foundry_identity" | grep -q 'value: "operator"' \
    && grep -A1 -- '- name: FOUNDRY_IDENTITY_NAMESPACES$' "$foundry_identity" | grep -q 'value: "ferrum"'; then
  ok "ferrum-foundry: fixed role and namespaces are injected unencoded (fromEnv)"
else
  bad "ferrum-foundry: fixed role/namespaces are not injected as plain fromEnv values"
fi

# 3e. The bundled oauth2-proxy refreshes sessions with the identity provider and bounds their
# lifetime, in both topologies: without --cookie-refresh a user disabled at the provider keeps the
# Foundry role of an existing session for the cookie's whole lifetime (168h by default).
for topo in sidecar deployment; do
  if helm template t "$K8S/helm/charts/ferrum-foundry" -f "$K8S/helm/charts/ferrum-foundry/ci/oauth2-$topo-values.yaml" \
      --namespace ferrum --kube-version "$KUBE_VERSION" >"$OUT/rendered-foundry-session-$topo.yaml" 2>/dev/null \
      && grep -qx -- ' *- --cookie-refresh=1m' "$OUT/rendered-foundry-session-$topo.yaml" \
      && grep -qx -- ' *- --cookie-expire=8h' "$OUT/rendered-foundry-session-$topo.yaml"; then
    ok "ferrum-foundry ($topo): oauth2-proxy refreshes sessions after 1m and expires cookies after 8h"
  else
    bad "ferrum-foundry ($topo): oauth2-proxy sessions are not refreshed (--cookie-refresh) or not bounded (--cookie-expire)"
  fi
done
# `helm upgrade --reuse-values` keeps the previous chart's defaults, which lack the two keys.
if helm template t "$K8S/helm/charts/ferrum-foundry" -f "$K8S/helm/charts/ferrum-foundry/ci/oauth2-sidecar-values.yaml" \
    --set oauth2Proxy.cookieRefresh=null --set oauth2Proxy.cookieExpire=null \
    --namespace ferrum --kube-version "$KUBE_VERSION" >"$OUT/rendered-foundry-session-reuse.yaml" 2>/dev/null \
    && grep -qx -- ' *- --cookie-refresh=1m' "$OUT/rendered-foundry-session-reuse.yaml" \
    && grep -qx -- ' *- --cookie-expire=8h' "$OUT/rendered-foundry-session-reuse.yaml"; then
  ok "ferrum-foundry: values without the session keys (helm upgrade --reuse-values) still refresh and bound sessions"
else
  bad "ferrum-foundry: values without the session keys (helm upgrade --reuse-values) do not render the session defaults"
fi

# 4. Negative renders: each must FAIL with the expected message --------------------------------------
FOUNDRY="$K8S/helm/charts/ferrum-foundry"
NEXUS="$K8S/helm/charts/ferrum-nexus"
POSTGRES="$K8S/helm/charts/bastion-postgres"
FOUNDRY_CI="$FOUNDRY/ci/trusted-proxy-values.yaml"
NEXUS_CI="$NEXUS/ci/postgres-values.yaml"
expect_refused() {   # expect_refused DESCRIPTION EXPECTED-SUBSTRING helm-template-args...
  local desc=$1 want=$2 err
  shift 2
  if err=$(helm template neg "$@" --namespace ferrum --kube-version "$KUBE_VERSION" 2>&1 >/dev/null); then
    bad "refused: $desc (render succeeded)"
  elif printf '%s' "$err" | grep -F -- "$want" >/dev/null; then
    ok "refused: $desc"
  else
    bad "refused: $desc (unexpected error: $(printf '%s' "$err" | head -2))"
  fi
}
expect_refused "foundry empty image digest" "digest is required" "$FOUNDRY" -f "$FOUNDRY_CI" --set image.digest=
expect_refused "foundry tag in repository" "without tag or digest" "$FOUNDRY" -f "$FOUNDRY_CI" --set image.repository=docker.io/ferrumedge/ferrum-foundry:v1.4.0
expect_refused "foundry static auth without allowInsecureStatic" "auth.mode=static is refused" "$FOUNDRY" -f "$FOUNDRY_CI" --set auth.mode=static
expect_refused "foundry plaintext admin URL" "plaintext http://" "$FOUNDRY" -f "$FOUNDRY_CI" --set edge.adminUrl=http://edge-admin:9000
expect_refused "foundry ingress without identity proxy" "without an identity-aware proxy" "$FOUNDRY" -f "$FOUNDRY_CI" --set ingress.enabled=true --set 'ingress.hosts={foundry.example.com}'
expect_refused "foundry grace period <= shutdown timeout" "must exceed FERRUM_SHUTDOWN_TIMEOUT" "$FOUNDRY" -f "$FOUNDRY_CI" --set terminationGracePeriodSeconds=5
expect_refused "foundry reserved extraEnv" "extraEnv must not set FERRUM_JWT_SECRET" "$FOUNDRY" -f "$FOUNDRY_CI" --set 'extraEnv[0].name=FERRUM_JWT_SECRET' --set 'extraEnv[0].value=x'
expect_refused "foundry unknown values key (strict schema)" "additional properties" "$FOUNDRY" -f "$FOUNDRY_CI" --set notAKey=true
FOUNDRY_OAUTH2_CI="$FOUNDRY/ci/oauth2-sidecar-values.yaml"
expect_refused "foundry oauth2-proxy session refresh disabled" "does not match pattern" "$FOUNDRY" -f "$FOUNDRY_OAUTH2_CI" --set oauth2Proxy.cookieRefresh=0s
expect_refused "foundry oauth2-proxy session refresh not shorter than the cookie lifetime" "must be shorter than oauth2Proxy.cookieExpire" "$FOUNDRY" -f "$FOUNDRY_OAUTH2_CI" --set oauth2Proxy.cookieRefresh=8h
# Foundry custom identity claims must be loaded into the oauth2-proxy session (#13): every custom
# userClaim/roleClaim/namespacesClaim is listed in the provider's additionalClaims.
if helm template t "$FOUNDRY" -f "$FOUNDRY/ci/oauth2-sidecar-values.yaml" --namespace ferrum \
    --kube-version "$KUBE_VERSION" --set oauth2Proxy.userClaim=qa_login \
    --set oauth2Proxy.roleClaim=qa_access --set oauth2Proxy.namespacesClaim=qa_namespaces 2>/dev/null \
    | grep -A3 -- 'additionalClaims:$' | tr -d ' ' | tr '\n' ' ' | grep -q -- '-qa_login -qa_access -qa_namespaces'; then
  ok "ferrum-foundry: custom identity claims are listed in additionalClaims"
else
  bad "ferrum-foundry: custom identity claims are missing from additionalClaims"
fi

# The oauth2-proxy alpha config must list every Foundry identity header with
# preserveRequestValue: false, whatever the configuration, so a client-supplied copy is stripped. A
# namespace header with no configured source injects nothing (an empty values list) rather than
# letting a claim-derived non-admin role pick its own namespace grant.
foundry_identity_headers() {  # foundry_identity_headers DESCRIPTION WANT-NAMESPACE-VALUES(0|1) helm-args...
  local desc=$1 want_ns=$2 rendered
  shift 2
  if ! rendered=$(helm template t "$FOUNDRY" -f "$FOUNDRY/ci/oauth2-sidecar-values.yaml" --namespace ferrum \
      --kube-version "$KUBE_VERSION" "$@" 2>&1); then
    bad "ferrum-foundry identity headers: $desc (render failed: $(printf '%s' "$rendered" | head -2))"
    return
  fi
  if printf '%s' "$rendered" | "${PYTHON:-python3}" -I -c '
import sys, yaml
want_ns = sys.argv[1] == "1"
docs = [d for d in yaml.safe_load_all(sys.stdin) if d and d.get("kind") == "ConfigMap"]
cfgs = [yaml.safe_load(d["data"]["alpha-config.yaml"]) for d in docs if "alpha-config.yaml" in (d.get("data") or {})]
if len(cfgs) != 1:
    sys.exit("expected one alpha-config.yaml, found %d" % len(cfgs))
headers = {h["name"].lower(): h for h in cfgs[0].get("injectRequestHeaders") or []}
for name in ("x-ferrum-auth-secret", "x-forwarded-user", "x-ferrum-role", "x-ferrum-namespaces"):
    h = headers.get(name)
    if h is None or h.get("preserveRequestValue") is not False:
        sys.exit("%s is not stripped" % name)
ns_values = headers["x-ferrum-namespaces"].get("values")
if not isinstance(ns_values, list) or bool(ns_values) != want_ns:
    sys.exit("x-ferrum-namespaces values %r" % (ns_values,))
' "$want_ns"; then
    ok "ferrum-foundry identity headers: $desc"
  else
    bad "ferrum-foundry identity headers: $desc"
  fi
}
foundry_identity_headers "fixed role and namespaces" 1
foundry_identity_headers "namespaces claim" 1 --set oauth2Proxy.namespacesClaim=qa_namespaces --set oauth2Proxy.namespaces=
foundry_identity_headers "role claim, no namespace source" 0 --set oauth2Proxy.roleClaim=qa_access --set oauth2Proxy.namespaces=
foundry_identity_headers "fixed admin, no namespace source" 0 --set oauth2Proxy.role=admin --set oauth2Proxy.namespaces=
expect_refused "nexus missing publicUrl" "publicUrl is required" "$NEXUS" -f "$NEXUS_CI" --set publicUrl=
expect_refused "nexus postgres without db secret" "requires database.existingSecret" "$NEXUS" -f "$NEXUS_CI" --set database.existingSecret=
expect_refused "nexus empty image digest" "digest is required" "$NEXUS" -f "$NEXUS_CI" --set image.digest=
expect_refused "postgres missing existingSecret" "existingSecret is required" "$POSTGRES" --set existingSecret=
expect_refused "gateway image.digest key (upstream schema)" "additional properties" "$GATEWAY" --set image.digest=sha256:abc
# The HTTP/3 port rule must flag a Service UDP port that differs from FERRUM_PROXY_HTTPS_PORT.
expect_port_mismatch() {   # expect_port_mismatch DESCRIPTION helm-template-args...
  local desc=$1 f="$OUT/rendered-negative-h3.yaml" verdict
  shift
  if ! helm template neg "$@" --namespace ferrum --kube-version "$KUBE_VERSION" >"$f" 2>"$f.err"; then
    bad "HTTP/3 port rule negative did not render: $desc ($(head -2 "$f.err"))"
    return
  fi
  verdict=$(h3_port_rule "$f")
  case "$verdict" in
    mismatch*) ok "HTTP/3 port rule flags: $desc (${verdict#mismatch })" ;;
    *) bad "HTTP/3 port rule missed: $desc ($verdict)" ;;
  esac
}
H3_PROFILE="$K8S/helm/values-profiles/gateway-http3/ferrum-edge.yaml"
expect_port_mismatch "HTTP/3 on chart default ports (container 8443, Service 443)" "$GATEWAY" \
  -f "$K8S/helm/values-profiles/gateway/ferrum-edge.yaml" --set-string env.FERRUM_ENABLE_HTTP3=true \
  --set tls.frontend.enabled=true --set-string tls.frontend.secretName=ferrum-edge-frontend-tls
expect_port_mismatch "gateway-http3 with ports.proxyHttps=8443" "$GATEWAY" -f "$H3_PROFILE" --set ports.proxyHttps=8443
expect_port_mismatch "gateway-http3 with service.httpsPort=8443" "$GATEWAY" -f "$H3_PROFILE" --set service.httpsPort=8443

# 5. Kustomize --------------------------------------------------------------------------------------
if "$K8S/kustomize/regenerate-base.sh" --check >"$OUT/kustomize-check.log" 2>&1; then
  ok "kustomize base is up to date with the vendored chart"
else
  bad "kustomize base is stale: run kubernetes/kustomize/regenerate-base.sh"
fi
rm -rf "$OUT/kustomize"
mkdir -p "$OUT/kustomize"
for dir in base overlays/dev overlays/prod; do
  label=$(basename "$dir")
  if kubectl kustomize "$K8S/kustomize/$dir" >"$OUT/kustomize/$label.yaml" 2>"$OUT/kustomize/$label.err"; then
    ok "kubectl kustomize $dir"
  else
    bad "kubectl kustomize $dir: $(head -3 "$OUT/kustomize/$label.err")"
  fi
done
kubeconform_dir kustomize "$OUT/kustomize"

# 6. Plain manifests and GitOps examples --------------------------------------------------------------
kubeconform_dir manifests "$K8S/manifests"
kubeconform_dir gitops "$ROOT/gitops/argocd" "$ROOT/gitops/flux"
# Each Argo CD environment needs its own destination (fixed release names), admitted by the AppProject.
if "${PYTHON:-python3}" "$ROOT/tests/e2e/kubernetes/check-gitops-destinations.py" "$ROOT/gitops/argocd" \
    >"$OUT/gitops-destinations.log" 2>&1; then
  ok "Argo CD destinations: one per environment, all in the AppProject"
else
  bad "Argo CD destinations (see $OUT/gitops-destinations.log)"
  sed 's/^/      /' "$OUT/gitops-destinations.log" | head -20
fi
# The sample ResourceQuota (sized for api-management) must admit that profile's Services: a
# LoadBalancer Service is also allocated one NodePort per port, and services.nodeports counts them.
# Checked for the profile as shipped and with frontend TLS + HTTP/3 (https and https-quic ports).
if helm template ferrum-edge "$GATEWAY" --namespace ferrum --kube-version "$KUBE_VERSION" \
    -f "$K8S/helm/values-profiles/api-management/ferrum-edge.yaml" --set ports.proxyHttps=8443 \
    --set tls.frontend.enabled=true --set-string tls.frontend.secretName=ferrum-edge-frontend-tls \
    --set-string env.FERRUM_ENABLE_HTTP3=true \
    >"$OUT/rendered/quota-ferrum-edge-tls-h3.yaml" 2>"$OUT/rendered/quota-ferrum-edge-tls-h3.err" \
    && "${PYTHON:-python3}" - "$K8S/manifests/resourcequota-example.yaml" "$OUT/rendered" <<'PY'
import glob, os, sys, yaml
hard = yaml.safe_load(open(sys.argv[1]))["spec"]["hard"]
rendered = sys.argv[2]
profile = sorted(glob.glob(os.path.join(rendered, "api-management-*.yaml")))
assert profile, "no api-management renders"
def need(files):
    lbs = nodeports = 0
    for f in files:
        for d in yaml.safe_load_all(open(f)):
            if not isinstance(d, dict) or d.get("kind") != "Service":
                continue
            spec = d.get("spec") or {}
            kind = spec.get("type", "ClusterIP")
            if kind == "LoadBalancer":
                lbs += 1
            if kind == "NodePort" or (kind == "LoadBalancer" and spec.get("allocateLoadBalancerNodePorts", True)):
                nodeports += len(spec.get("ports") or [])
    return lbs, nodeports
variants = {
    "as shipped": profile,
    "frontend TLS + HTTP/3": [f for f in profile if not f.endswith("api-management-ferrum-edge.yaml")]
    + [os.path.join(rendered, "quota-ferrum-edge-tls-h3.yaml")],
}
for name, files in variants.items():
    lbs, nodeports = need(files)
    assert lbs >= 1 and nodeports >= 1, (name, lbs, nodeports)
    assert lbs <= int(hard["services.loadbalancers"]), (name, "loadbalancers", lbs, hard)
    assert nodeports <= int(hard["services.nodeports"]), (name, "nodeports", nodeports, hard)
PY
then
  ok "resourcequota-example admits the api-management Services (LoadBalancer NodePorts included)"
else
  bad "resourcequota-example refuses an api-management Service (services.nodeports / services.loadbalancers)"
fi
# Nexus SQLite PVC must carry both helm keep and Argo CD Prune=false so automated pruning cannot delete data,
# plus Argo CD IgnoreExtraneous so the retained claim does not hold the Application OutOfSync after a switch
# to PostgreSQL, and custom persistence.annotations options must merge cleanly without duplicate keys.
if grep -q 'helm.sh/resource-policy: keep' "$OUT/rendered/local-ferrum-nexus.yaml" \
    && grep -q 'argocd.argoproj.io/sync-options: Prune=false' "$OUT/rendered/local-ferrum-nexus.yaml" \
    && grep -q 'argocd.argoproj.io/compare-options: IgnoreExtraneous' "$OUT/rendered/local-ferrum-nexus.yaml"; then
  ok "ferrum-nexus SQLite PVC carries helm keep, Argo CD Prune=false and IgnoreExtraneous annotations"
else
  bad "ferrum-nexus SQLite PVC missing helm keep, sync-options: Prune=false or compare-options: IgnoreExtraneous"
fi
if helm template ferrum-nexus "$K8S/helm/charts/ferrum-nexus" --namespace ferrum --kube-version "$KUBE_VERSION" \
    -f "$K8S/helm/values-profiles/local/ferrum-nexus.yaml" --set-string "image.digest=$PLACEHOLDER_DIGEST" \
    --set-string 'persistence.annotations.argocd\.argoproj\.io/sync-options=Delete=false\,Prune=true' \
    --set-string 'persistence.annotations.argocd\.argoproj\.io/compare-options=IgnoreExtraneous\, ServerSideDiff=true' \
    >"$OUT/rendered/local-ferrum-nexus-custom-sync.yaml" 2>"$OUT/rendered/local-ferrum-nexus-custom-sync.err" \
    && "${PYTHON:-python3}" - "$OUT/rendered/local-ferrum-nexus-custom-sync.yaml" <<'PY'
import sys, yaml
docs = list(yaml.safe_load_all(open(sys.argv[1])))
pvcs = [d for d in docs if isinstance(d, dict) and d.get("kind") == "PersistentVolumeClaim"]
assert len(pvcs) == 1, pvcs
ann = pvcs[0]["metadata"]["annotations"]
assert ann.get("helm.sh/resource-policy") == "keep", ann
opts = [o.strip() for o in ann.get("argocd.argoproj.io/sync-options", "").split(",") if o.strip()]
assert "Delete=false" in opts and "Prune=false" in opts and "Prune=true" not in opts, opts
cmp = [o.strip() for o in ann.get("argocd.argoproj.io/compare-options", "").split(",") if o.strip()]
assert cmp == ["ServerSideDiff=true", "IgnoreExtraneous"], cmp
# Ensure no duplicate key lines in the PVC block.
raw = open(sys.argv[1]).read()
assert raw.count("argocd.argoproj.io/sync-options:") == 1, raw
assert raw.count("argocd.argoproj.io/compare-options:") == 1, raw
PY
then
  ok "ferrum-nexus SQLite PVC merges custom Argo CD sync/compare-options while preserving Prune=false and IgnoreExtraneous"
else
  bad "ferrum-nexus SQLite PVC failed custom Argo CD sync/compare-options merge check"
fi

echo
echo "static: $CHECKS checks, $FAILURES failed (outputs in $OUT)"
[ "$FAILURES" = 0 ]
