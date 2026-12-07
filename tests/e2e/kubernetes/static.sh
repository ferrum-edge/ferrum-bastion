#!/usr/bin/env bash
# Static checks for the Kubernetes bundle (no cluster needed):
#   1. vendored charts are byte-identical to UPSTREAM.md;
#   2. `helm lint --strict` on every bridge chart (each ci/*.yaml) and the vendored gateway chart;
#   3. `helm template` for every values profile (+ the kind e2e overrides) -> kubeconform -strict;
#   4. negative renders: unsafe or unbootable values must be refused;
#   5. kustomize base is current and every overlay builds -> kubeconform;
#   6. kubernetes/manifests and gitops examples -> kubeconform.
# CRDs (ServiceMonitor, HTTPRoute, ExternalSecret, Argo CD, Flux, ...) are validated against the
# datreeio CRDs-catalog schemas; nothing is skipped with -ignore-missing-schemas.
# A successful render is NOT a deployment test (tests/e2e/kubernetes/run.sh is).
#
# Requirements: helm, kubeconform, kubectl (kustomize). Network access for the first kubeconform
# run (schemas are cached in tests/e2e/kubernetes/.work/static/kubeconform-cache).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
K8S="$ROOT/kubernetes"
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
if helm lint --strict "$K8S/helm/vendor/ferrum-gateway" >"$OUT/lint-ferrum-gateway.log" 2>&1; then
  ok "helm lint --strict vendor/ferrum-gateway (default values)"
else
  bad "helm lint --strict vendor/ferrum-gateway"
fi

# 3. Profiles -> helm template -> kubeconform -------------------------------------------------------
chart_for() {
  case "$1" in
    ferrum-edge|ferrum-cp|ferrum-dp) echo "$K8S/helm/vendor/ferrum-gateway" ;;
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
kubeconform_dir profiles "$OUT/rendered"

# 4. Negative renders: each must FAIL with the expected message --------------------------------------
FOUNDRY="$K8S/helm/charts/ferrum-foundry"
NEXUS="$K8S/helm/charts/ferrum-nexus"
POSTGRES="$K8S/helm/charts/bastion-postgres"
GATEWAY="$K8S/helm/vendor/ferrum-gateway"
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
expect_refused "foundry tag in repository" "without tag or digest" "$FOUNDRY" -f "$FOUNDRY_CI" --set image.repository=docker.io/ferrumedge/ferrum-foundry:v1.0.0
expect_refused "foundry static auth without allowInsecureStatic" "auth.mode=static is refused" "$FOUNDRY" -f "$FOUNDRY_CI" --set auth.mode=static
expect_refused "foundry plaintext admin URL" "plaintext http://" "$FOUNDRY" -f "$FOUNDRY_CI" --set edge.adminUrl=http://edge-admin:9000
expect_refused "foundry ingress without identity proxy" "without an identity-aware proxy" "$FOUNDRY" -f "$FOUNDRY_CI" --set ingress.enabled=true --set 'ingress.hosts={foundry.example.com}'
expect_refused "foundry grace period <= shutdown timeout" "must exceed FERRUM_SHUTDOWN_TIMEOUT" "$FOUNDRY" -f "$FOUNDRY_CI" --set terminationGracePeriodSeconds=5
expect_refused "foundry reserved extraEnv" "extraEnv must not set FERRUM_JWT_SECRET" "$FOUNDRY" -f "$FOUNDRY_CI" --set 'extraEnv[0].name=FERRUM_JWT_SECRET' --set 'extraEnv[0].value=x'
expect_refused "foundry unknown values key (strict schema)" "additional properties" "$FOUNDRY" -f "$FOUNDRY_CI" --set notAKey=true
expect_refused "nexus missing publicUrl" "publicUrl is required" "$NEXUS" -f "$NEXUS_CI" --set publicUrl=
expect_refused "nexus postgres without db secret" "requires database.existingSecret" "$NEXUS" -f "$NEXUS_CI" --set database.existingSecret=
expect_refused "nexus empty image digest" "digest is required" "$NEXUS" -f "$NEXUS_CI" --set image.digest=
expect_refused "postgres missing existingSecret" "existingSecret is required" "$POSTGRES" --set existingSecret=
expect_refused "gateway image.digest key (upstream schema)" "additional properties" "$GATEWAY" --set image.digest=sha256:abc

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

echo
echo "static: $CHECKS checks, $FAILURES failed (outputs in $OUT)"
[ "$FAILURES" = 0 ]
