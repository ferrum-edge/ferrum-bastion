#!/usr/bin/env bash
# Browser sign-in through the ferrum-foundry chart's oauth2-proxy configuration, with the
# catalog-pinned oauth2-proxy image, for every case in cases/*.case:
#
#   tests/integration/foundry-oidc/run.sh [case name...]
#
# For each case the chart is rendered with `helm template` (ci/oauth2-sidecar-values.yaml plus the
# case's --set arguments). The rendered alpha config, container arguments and environment are used
# unchanged. Containers (removed on exit):
#   bastion-foundry-oidc-it-issuer    test OIDC provider (stub.py issuer) on HTTPS, throwaway CA
#   bastion-foundry-oidc-it-proxy     oauth2-proxy v7.15.6 as rendered, 127.0.0.1:${FOUNDRY_OIDC_IT_PROXY_PORT:-28081}
#   bastion-foundry-oidc-it-foundry   stands in for Foundry in the proxy's network namespace (the
#                                     sidecar topology's 127.0.0.1:8080) and echoes request headers
# stub.py signin then follows the sign-in redirects like a browser, sends spoofed identity headers,
# and checks the X-Forwarded-User, X-Ferrum-Role, X-Ferrum-Namespaces and X-Ferrum-Auth-Secret
# headers Foundry receives. A case file sets HELM_ARGS (array), IDP_CLAIMS (JSON object added to
# the ID token and userinfo), EXPECT_USER (default alice@example.com, the stub's email), EXPECT_ROLE
# and EXPECT_NAMESPACES (empty: header must be absent).
# Requires docker, helm, yq (mikefarah v4), openssl, python3. Results: .work/<run>/results.txt.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
chart="$repo/kubernetes/helm/charts/ferrum-foundry"

# Pinned images. The oauth2-proxy reference must equal catalog/dependencies.yaml (checked below).
readonly PROXY_IMAGE="quay.io/oauth2-proxy/oauth2-proxy:v7.15.6@sha256:c3415e8660af553f5e18f5d90db050614c02493c0ac6260ac59442f6d9b12048"
# Test-only stub image (same pin as tests/integration/migration).
readonly STUB_IMAGE="python:3.13-alpine@sha256:7984cf56ceaddebe4fefeb75d64000b9f45d8b77b11a09b24524da6cdc3af0c8"
readonly NET="bastion-foundry-oidc-it-net"
readonly ISSUER="bastion-foundry-oidc-it-issuer" PROXY="bastion-foundry-oidc-it-proxy"
readonly FOUNDRY="bastion-foundry-oidc-it-foundry"
readonly ISSUER_HOST="oidc-issuer" ISSUER_PORT_IN=8443
readonly PROXY_PORT="${FOUNDRY_OIDC_IT_PROXY_PORT:-28081}" ISSUER_PORT="${FOUNDRY_OIDC_IT_ISSUER_PORT:-28082}"

for tool in docker helm yq openssl python3; do
  command -v "$tool" >/dev/null 2>&1 || { echo "run.sh: $tool is required" >&2; exit 2; }
done
grep -q "$PROXY_IMAGE" "$repo/catalog/dependencies.yaml" \
  || { echo "run.sh: oauth2-proxy reference differs from catalog/dependencies.yaml" >&2; exit 2; }

mkdir -p "$here/.work"
work="$(mktemp -d "$here/.work/run.XXXXXX")"
results="$work/results.txt"
: >"$results"
note() { printf '%s\n' "$*" | tee -a "$results"; }

cleanup() {
  docker rm -f "$FOUNDRY" "$PROXY" "$ISSUER" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -f "${work:-/nonexistent}"/pki/*.key "${work:-/nonexistent}"/pki/*.der \
    "${work:-/nonexistent}"/*/issuer/*.key "${work:-/nonexistent}"/*/issuer/*.der
}
trap cleanup EXIT
cleanup

# --- throwaway CA, issuer TLS certificate and ID-token signing key -------------------------------
pki="$work/pki"
mkdir -p "$pki"
(
  cd "$pki"
  openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.crt -days 1 -sha256 \
    -subj "/CN=bastion-foundry-oidc-it CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "subjectKeyIdentifier=hash" 2>/dev/null
  openssl req -new -newkey rsa:2048 -nodes -keyout issuer.key -out issuer.csr \
    -subj "/CN=$ISSUER_HOST" 2>/dev/null
  printf '%s\n' "subjectAltName=DNS:$ISSUER_HOST,IP:127.0.0.1" "extendedKeyUsage=serverAuth" \
    "authorityKeyIdentifier=keyid" "subjectKeyIdentifier=hash" >issuer.ext
  openssl x509 -req -in issuer.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 1 -sha256 \
    -extfile issuer.ext -out issuer.crt 2>/dev/null
  openssl genrsa -out signing.key 2048 2>/dev/null
  openssl rsa -in signing.key -traditional -outform DER -out signing.der 2>/dev/null
  chmod 0644 issuer.key signing.der
)

docker network create "$NET" >/dev/null
stub_container() {  # stub_container <name> <files dir> <docker run options...> -- <stub.py arguments...>
  local name="$1" files="$2"; shift 2
  local opts=()
  while [ "$1" != "--" ]; do opts+=("$1"); shift; done
  shift
  cp "$here/stub.py" "$files/stub.py"
  chmod 0755 "$files"
  docker create --name "$name" "${opts[@]}" --read-only --cap-drop ALL \
    --security-opt no-new-privileges --user 65532:65532 -v "$files:/stub:ro" "$STUB_IMAGE" \
    python3 -I /stub/stub.py "$@" >/dev/null || return 1
}

run_case() {  # run_case <case file>
  local case_file="$1" name
  name="$(basename "$case_file" .case)"
  local HELM_ARGS=() IDP_CLAIMS="{}" EXPECT_USER="alice@example.com" EXPECT_ROLE="" EXPECT_NAMESPACES=""
  # shellcheck source=/dev/null
  . "$case_file"
  local dir="$work/$name"
  mkdir -p "$dir/cfg"
  docker rm -f "$FOUNDRY" "$PROXY" "$ISSUER" >/dev/null 2>&1 || true

  # run_case runs in an `||` list, where errexit is off: every step checks its own status.
  if ! helm template t "$chart" -f "$chart/ci/oauth2-sidecar-values.yaml" \
      --set "oauth2Proxy.issuerUrl=https://$ISSUER_HOST:$ISSUER_PORT_IN" "${HELM_ARGS[@]}" \
      >"$dir/rendered.yaml" 2>"$dir/render.err"; then
    note "FAIL $name: helm template failed: $(head -3 "$dir/render.err" | tr '\n' ' ')"
    return 1
  fi
  local cm='select(.kind == "ConfigMap" and .metadata.name == "t-ferrum-foundry-oauth2-proxy")'
  yq "$cm | .data[\"alpha-config.yaml\"]" "$dir/rendered.yaml" >"$dir/cfg/alpha-config.yaml" \
    && [ -s "$dir/cfg/alpha-config.yaml" ] \
    || { note "FAIL $name: no oauth2-proxy alpha config in the render"; return 1; }
  local c='select(.kind == "Deployment") | .spec.template.spec.containers[] | select(.name == "oauth2-proxy")'
  local args=() envs=() line
  while IFS= read -r line; do [ -n "$line" ] && [ "$line" != "---" ] && args+=("$line"); done \
    < <(yq "$c | .args[]" "$dir/rendered.yaml")
  [ "${#args[@]}" -gt 0 ] || { note "FAIL $name: no oauth2-proxy container in the render"; return 1; }
  # Literal env values are used as rendered; Secret-backed ones get throwaway test values.
  local cookie_secret trusted_secret
  cookie_secret="$(openssl rand -hex 16)"
  trusted_secret="$(openssl rand -hex 32)"
  while IFS=$'\t' read -r env_name kind value; do
    [ -n "$env_name" ] && [ "$env_name" != "---" ] || continue
    if [ "$kind" = "true" ]; then
      envs+=(-e "$env_name=$value")
      continue
    fi
    case "$env_name" in
      OAUTH2_PROXY_COOKIE_SECRET) envs+=(-e "$env_name=$cookie_secret") ;;
      FOUNDRY_OAUTH2_CLIENT_ID) envs+=(-e "$env_name=foundry-it") ;;
      FOUNDRY_OAUTH2_CLIENT_SECRET) envs+=(-e "$env_name=$(openssl rand -hex 16)") ;;
      FERRUM_TRUSTED_PROXY_SECRET) envs+=(-e "$env_name=$trusted_secret") ;;
      *) echo "run.sh: $name: no test value for Secret-backed $env_name" >&2; return 1 ;;
    esac
  done < <(yq "$c | .env[] | [.name, (has(\"value\") | tostring), (.value // \"\")] | @tsv" "$dir/rendered.yaml")

  mkdir -p "$dir/issuer" "$dir/foundry"
  cp "$pki/issuer.crt" "$pki/issuer.key" "$pki/signing.der" "$dir/issuer/"
  stub_container "$ISSUER" "$dir/issuer" --network "$NET" --network-alias "$ISSUER_HOST" \
    -p "127.0.0.1:$ISSUER_PORT:$ISSUER_PORT_IN" -- issuer "https://$ISSUER_HOST:$ISSUER_PORT_IN" \
    "$ISSUER_PORT_IN" /stub/issuer.crt /stub/issuer.key /stub/signing.der "$IDP_CLAIMS" \
    || { note "FAIL $name: could not create $ISSUER"; return 1; }
  docker start "$ISSUER" >/dev/null || { note "FAIL $name: could not start $ISSUER"; return 1; }
  local i
  for i in $(seq 1 30); do
    python3 -I -c 'import ssl,sys,urllib.request; urllib.request.urlopen(sys.argv[1], context=ssl.create_default_context(cafile=sys.argv[2]), timeout=2)' \
      "https://127.0.0.1:$ISSUER_PORT/.well-known/openid-configuration" "$pki/ca.crt" 2>/dev/null && break
    [ "$i" -lt 30 ] || { note "FAIL $name: test issuer did not start"; docker logs "$ISSUER" >"$dir/issuer.log" 2>&1; return 1; }
    sleep 1
  done

  # SSL_CERT_FILE: the proxy trusts the throwaway CA, as an operator would mount an issuer CA.
  mkdir -p "$dir/ca" && cp "$pki/ca.crt" "$dir/ca/ca.crt"
  chmod 0755 "$dir/cfg" "$dir/ca"
  chmod 0644 "$dir/cfg/alpha-config.yaml" "$dir/ca/ca.crt"
  docker create --name "$PROXY" --network "$NET" -p "127.0.0.1:$PROXY_PORT:4180" \
    --read-only --cap-drop ALL --security-opt no-new-privileges \
    -v "$dir/cfg:/etc/oauth2-proxy:ro" -v "$dir/ca:/etc/oauth2-proxy-ca:ro" \
    -e SSL_CERT_FILE=/etc/oauth2-proxy-ca/ca.crt "${envs[@]}" "$PROXY_IMAGE" "${args[@]}" >/dev/null \
    || { note "FAIL $name: could not create $PROXY"; return 1; }
  docker start "$PROXY" >/dev/null || { note "FAIL $name: could not start $PROXY"; return 1; }
  stub_container "$FOUNDRY" "$dir/foundry" --network "container:$PROXY" -- upstream 8080 \
    || { note "FAIL $name: could not create $FOUNDRY"; return 1; }
  docker start "$FOUNDRY" >/dev/null || { note "FAIL $name: could not start $FOUNDRY"; return 1; }

  local expect rc=0
  expect="$(python3 -I -c 'import json,sys; print(json.dumps({"user": sys.argv[1], "role": sys.argv[2], "namespaces": sys.argv[3] or None}))' \
    "$EXPECT_USER" "$EXPECT_ROLE" "$EXPECT_NAMESPACES")"
  for i in $(seq 1 30); do
    python3 -I -c 'import sys,urllib.request; urllib.request.urlopen(sys.argv[1], timeout=2)' \
      "http://127.0.0.1:$PROXY_PORT/ping" 2>/dev/null && break
    [ "$i" -lt 30 ] || { rc=1; break; }
    sleep 1
  done
  if [ "$rc" -eq 0 ]; then
    IT_TRUSTED_PROXY_SECRET="$trusted_secret" python3 -I "$here/stub.py" signin "$PROXY_PORT" \
      "$ISSUER_PORT" "$pki/ca.crt" "$expect" >"$dir/signin.txt" 2>&1 || rc=$?
  fi
  docker logs "$PROXY" >"$dir/proxy.log" 2>&1 || true
  docker logs "$ISSUER" >"$dir/issuer.log" 2>&1 || true
  if [ "$rc" -eq 0 ]; then
    note "PASS $name: $(cat "$dir/signin.txt")"
  else
    note "FAIL $name: $(cat "$dir/signin.txt" 2>/dev/null || echo "oauth2-proxy did not start; see $dir/proxy.log")"
  fi
  return "$rc"
}

failures=0
if [ "$#" -gt 0 ]; then
  cases=()
  for c in "$@"; do cases+=("$here/cases/$c.case"); done
else
  cases=("$here"/cases/*.case)
fi
for case_file in "${cases[@]}"; do
  run_case "$case_file" || failures=$((failures + 1))
done
note "$(( ${#cases[@]} - failures ))/${#cases[@]} cases passed (results: $results)"
[ "$failures" -eq 0 ]
