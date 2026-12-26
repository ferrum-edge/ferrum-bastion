#!/usr/bin/env bash
# Browser sign-in through the ferrum-foundry chart's oauth2-proxy configuration, with the
# catalog-pinned oauth2-proxy image, for every case in cases/*.case:
#
#   tests/integration/foundry-oidc/run.sh [case name...]
#
# For each case the chart is rendered with `helm template` (ci/oauth2-sidecar-values.yaml plus the
# case's --set arguments). The rendered alpha config, container arguments and environment are used
# unchanged. Containers (removed on exit; the name prefix is ${FOUNDRY_OIDC_IT_PREFIX:-bastion-foundry-oidc-it}):
#   <prefix>-issuer    test OIDC provider (stub.py issuer) on HTTPS, throwaway CA
#   <prefix>-proxy     oauth2-proxy v7.15.6 as rendered, 127.0.0.1:${FOUNDRY_OIDC_IT_PROXY_PORT:-28081}
#   <prefix>-foundry   stands in for Foundry in the proxy's network namespace (the sidecar
#                      topology's 127.0.0.1:8080) and echoes request headers
# A case with TOPOLOGY=compose runs the Compose production overlay's front door instead
# (containers/compose): oauth2-proxy with the overlay's image and command line, and the overlay's
# nginx with config/nginx/bastion.conf and identity/ on 127.0.0.1:${FOUNDRY_OIDC_IT_PROXY_PORT:-28081}
# (HTTPS, server name foundry.example.com) in front of the Foundry stand-in.
# stub.py signin then follows the sign-in redirects like a browser, sends spoofed identity headers,
# and checks the X-Forwarded-User, X-Ferrum-Role, X-Ferrum-Namespaces and X-Ferrum-Auth-Secret
# headers Foundry receives. A case file sets HELM_ARGS (array), IDP_CLAIMS (JSON object added to
# the ID token and userinfo), EXPECT_USER (default alice@example.com, the stub's email), EXPECT_ROLE
# and EXPECT_NAMESPACES (empty: header must be absent). REFRESH_WAIT (seconds, longer than the
# cookie refresh period) also checks that the session is refreshed, that the browser receives the
# new cookie, and that the session ends once the identity provider disables the user;
# SPLIT_COOKIE=1 requires a session cookie split into several cookies.
# Requires docker, helm, yq (mikefarah v4), openssl, python3. Results: .work/<run>/results.txt.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
chart="$repo/kubernetes/helm/charts/ferrum-foundry"

# Pinned images. The oauth2-proxy reference must be the current suite's (checked below).
readonly PROXY_IMAGE="quay.io/oauth2-proxy/oauth2-proxy:v7.15.6@sha256:c3415e8660af553f5e18f5d90db050614c02493c0ac6260ac59442f6d9b12048"
# Test-only stub image (same pin as tests/integration/migration).
readonly STUB_IMAGE="python:3.13-alpine@sha256:7984cf56ceaddebe4fefeb75d64000b9f45d8b77b11a09b24524da6cdc3af0c8"
readonly PREFIX="${FOUNDRY_OIDC_IT_PREFIX:-bastion-foundry-oidc-it}"
readonly NET="$PREFIX-net"
readonly ISSUER="$PREFIX-issuer" PROXY="$PREFIX-proxy" FOUNDRY="$PREFIX-foundry" NGINX="$PREFIX-nginx"
readonly COMPOSE_DIR="$repo/containers/compose" FOUNDRY_HOST="foundry.example.com"
readonly ISSUER_HOST="oidc-issuer" ISSUER_PORT_IN=8443
readonly PROXY_PORT="${FOUNDRY_OIDC_IT_PROXY_PORT:-28081}" ISSUER_PORT="${FOUNDRY_OIDC_IT_ISSUER_PORT:-28082}"

for tool in docker helm yq openssl python3; do
  command -v "$tool" >/dev/null 2>&1 || { echo "run.sh: $tool is required" >&2; exit 2; }
done
# shellcheck source=tests/lib/suite-pins.sh
. "$repo/tests/lib/suite-pins.sh"
[ "$(suite_third_party_image "$repo" oauth2-proxy)" = "$PROXY_IMAGE" ] \
  || { echo "run.sh: oauth2-proxy reference differs from the current suite's" >&2; exit 2; }
[ "$(yq '.services.oauth2-proxy.image' "$COMPOSE_DIR/compose.production.yaml")" = "$PROXY_IMAGE" ] \
  || { echo "run.sh: oauth2-proxy reference differs from containers/compose/compose.production.yaml" >&2; exit 2; }

mkdir -p "$here/.work"
work="$(mktemp -d "$here/.work/run.XXXXXX")"
results="$work/results.txt"
: >"$results"
note() { printf '%s\n' "$*" | tee -a "$results"; }

cleanup() {
  docker rm -f "$NGINX" "$FOUNDRY" "$PROXY" "$ISSUER" >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
  rm -f "${work:-/nonexistent}"/pki/*.key "${work:-/nonexistent}"/pki/*.der \
    "${work:-/nonexistent}"/*/issuer/*.key "${work:-/nonexistent}"/*/issuer/*.der \
    "${work:-/nonexistent}"/*/tls/*.key "${work:-/nonexistent}"/*/nginx-secrets/*.conf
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
  # The Compose overlay's nginx serves foundry.example.com (and portal.example.com) over TLS.
  for n in foundry portal; do
    openssl req -new -newkey rsa:2048 -nodes -keyout "$n.key" -out "$n.csr" -subj "/CN=$n.example.com" 2>/dev/null
    printf '%s\n' "subjectAltName=DNS:$n.example.com" "extendedKeyUsage=serverAuth" >"$n.ext"
    openssl x509 -req -in "$n.csr" -CA ca.crt -CAkey ca.key -CAcreateserial -days 1 -sha256 \
      -extfile "$n.ext" -out "$n.crt" 2>/dev/null
  done
  chmod 0644 issuer.key signing.der foundry.key portal.key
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

# chart_proxy <name> <dir>: oauth2-proxy arguments, environment and alpha config from the chart.
chart_proxy() {
  local name="$1" dir="$2"
  # The callers run in an `||` list, where errexit is off: every step checks its own status.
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
  local line
  while IFS= read -r line; do [ -n "$line" ] && [ "$line" != "---" ] && args+=("$line"); done \
    < <(yq "$c | .args[]" "$dir/rendered.yaml")
  [ "${#args[@]}" -gt 0 ] || { note "FAIL $name: no oauth2-proxy container in the render"; return 1; }
  # Literal env values are used as rendered; Secret-backed ones get throwaway test values.
  while IFS=$'\t' read -r env_name kind value; do
    [ -n "$env_name" ] && [ "$env_name" != "---" ] || continue
    if [ "$kind" = "true" ]; then
      envs+=(-e "$env_name=$value")
      continue
    fi
    case "$env_name" in
      OAUTH2_PROXY_COOKIE_SECRET) envs+=(-e "$env_name=$(openssl rand -hex 16)") ;;
      FOUNDRY_OAUTH2_CLIENT_ID) envs+=(-e "$env_name=foundry-it") ;;
      FOUNDRY_OAUTH2_CLIENT_SECRET) envs+=(-e "$env_name=$(openssl rand -hex 16)") ;;
      FERRUM_TRUSTED_PROXY_SECRET) envs+=(-e "$env_name=$trusted_secret") ;;
      *) echo "run.sh: $name: no test value for Secret-backed $env_name" >&2; return 1 ;;
    esac
  done < <(yq "$c | .env[] | [.name, (has(\"value\") | tostring), (.value // \"\")] | @tsv" "$dir/rendered.yaml")
}

# compose_proxy <name>: oauth2-proxy arguments from the Compose production overlay, with this test
# network as BASTION_NETWORK_SUBNET, and the settings an operator puts in oauth2-proxy.env.
compose_proxy() {
  # shellcheck disable=SC2016 # the literal Compose variable reference
  local name="$1" subnet line var='${BASTION_NETWORK_SUBNET:-10.231.0.0/24}'
  subnet="$(docker network inspect "$NET" --format '{{(index .IPAM.Config 0).Subnet}}')" \
    || { note "FAIL $name: no subnet for $NET"; return 1; }
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    line="${line//"$var"/$subnet}"
    # shellcheck disable=SC2016 # a literal "${"
    case "$line" in *'${'*) note "FAIL $name: unhandled variable in the overlay's command: $line"; return 1 ;; esac
    args+=("$line")
  done < <(yq '.services.oauth2-proxy.command[]' "$COMPOSE_DIR/compose.production.yaml")
  [ "${#args[@]}" -gt 0 ] || { note "FAIL $name: no oauth2-proxy command in the overlay"; return 1; }
  envs+=(-e "OAUTH2_PROXY_OIDC_ISSUER_URL=https://$ISSUER_HOST:$ISSUER_PORT_IN"
    -e OAUTH2_PROXY_CLIENT_ID=foundry-it -e "OAUTH2_PROXY_CLIENT_SECRET=$(openssl rand -hex 16)"
    -e "OAUTH2_PROXY_COOKIE_SECRET=$(openssl rand -hex 16)"
    -e "OAUTH2_PROXY_REDIRECT_URL=https://$FOUNDRY_HOST/oauth2/callback"
    -e OAUTH2_PROXY_EMAIL_DOMAINS=example.com -e OAUTH2_PROXY_CODE_CHALLENGE_METHOD=S256)
}

# compose_nginx <name> <dir>: the overlay's nginx (image, flags, configuration) in front of
# oauth2-proxy and the Foundry stand-in, as compose.production.yaml runs it.
compose_nginx() {
  local name="$1" dir="$2" image
  image="$(yq '.services.proxy.image' "$COMPOSE_DIR/compose.production.yaml")"
  mkdir -p "$dir/nginx-secrets" "$dir/tls"
  # shellcheck disable=SC2016 # an nginx variable
  printf 'set $ferrum_proxy_secret "%s";\n' "$trusted_secret" >"$dir/nginx-secrets/ferrum-proxy-secret.conf"
  cp "$pki/foundry.crt" "$pki/foundry.key" "$pki/portal.crt" "$pki/portal.key" "$dir/tls/"
  chmod 0755 "$dir/nginx-secrets" "$dir/tls"
  chmod 0644 "$dir/nginx-secrets/ferrum-proxy-secret.conf" "$dir/tls/"*
  docker create --name "$NGINX" --network "$NET" -p "127.0.0.1:$PROXY_PORT:443" --read-only \
    --security-opt no-new-privileges --cap-drop ALL --cap-add CHOWN --cap-add DAC_OVERRIDE \
    --cap-add NET_BIND_SERVICE --cap-add SETGID --cap-add SETUID \
    --tmpfs /var/cache/nginx:mode=0755,size=64m --tmpfs /var/run:mode=0755,size=1m \
    --tmpfs /tmp:mode=1777,size=16m \
    -v "$COMPOSE_DIR/config/nginx/bastion.conf:/etc/nginx/conf.d/default.conf:ro" \
    -v "$COMPOSE_DIR/config/nginx/identity:/etc/nginx/identity:ro" \
    -v "$dir/nginx-secrets:/etc/nginx/secrets:ro" -v "$dir/tls:/etc/nginx/tls:ro" "$image" >/dev/null \
    || { note "FAIL $name: could not create $NGINX"; return 1; }
  docker start "$NGINX" >/dev/null || { note "FAIL $name: could not start $NGINX"; return 1; }
}

run_case() {  # run_case <case file>
  local case_file="$1" name
  name="$(basename "$case_file" .case)"
  local HELM_ARGS=() IDP_CLAIMS="{}" EXPECT_USER="alice@example.com" EXPECT_ROLE="" EXPECT_NAMESPACES=""
  local TOPOLOGY=chart REFRESH_WAIT="" SPLIT_COOKIE=""
  # shellcheck source=/dev/null
  . "$case_file"
  local dir="$work/$name"
  mkdir -p "$dir/cfg"
  docker rm -f "$NGINX" "$FOUNDRY" "$PROXY" "$ISSUER" >/dev/null 2>&1 || true

  local args=() envs=() trusted_secret
  trusted_secret="$(openssl rand -hex 32)"
  # run_case runs in an `||` list, where errexit is off: every step checks its own status.
  case "$TOPOLOGY" in
    chart) chart_proxy "$name" "$dir" || return 1 ;;
    compose) compose_proxy "$name" || return 1 ;;
    *) note "FAIL $name: unknown TOPOLOGY $TOPOLOGY"; return 1 ;;
  esac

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
  chmod 0644 "$dir/ca/ca.crt"
  local placement=() options='{}'
  if [ "$TOPOLOGY" = chart ]; then
    chmod 0644 "$dir/cfg/alpha-config.yaml"
    placement=(-p "127.0.0.1:$PROXY_PORT:4180" -v "$dir/cfg:/etc/oauth2-proxy:ro")
  else
    placement=(--network-alias oauth2-proxy)
  fi
  docker create --name "$PROXY" --network "$NET" "${placement[@]}" \
    --read-only --cap-drop ALL --security-opt no-new-privileges -v "$dir/ca:/etc/oauth2-proxy-ca:ro" \
    -e SSL_CERT_FILE=/etc/oauth2-proxy-ca/ca.crt "${envs[@]}" "$PROXY_IMAGE" "${args[@]}" >/dev/null \
    || { note "FAIL $name: could not create $PROXY"; return 1; }
  docker start "$PROXY" >/dev/null || { note "FAIL $name: could not start $PROXY"; return 1; }
  if [ "$TOPOLOGY" = chart ]; then
    stub_container "$FOUNDRY" "$dir/foundry" --network "container:$PROXY" -- upstream 8080 \
      || { note "FAIL $name: could not create $FOUNDRY"; return 1; }
  else
    stub_container "$FOUNDRY" "$dir/foundry" --network "$NET" --network-alias foundry -- upstream 8080 0.0.0.0 \
      || { note "FAIL $name: could not create $FOUNDRY"; return 1; }
  fi
  docker start "$FOUNDRY" >/dev/null || { note "FAIL $name: could not start $FOUNDRY"; return 1; }

  local expect rc=0
  expect="$(python3 -I -c 'import json,sys; print(json.dumps({"user": sys.argv[1], "role": sys.argv[2], "namespaces": sys.argv[3] or None}))' \
    "$EXPECT_USER" "$EXPECT_ROLE" "$EXPECT_NAMESPACES")"
  # A session that ended: nginx answers /api/ requests 401 (@signin); oauth2-proxy itself redirects
  # to the sign-in (skip-provider-button).
  options="$(python3 -I -c 'import json,sys; o = {"host": sys.argv[1] or None, "refreshWait": float(sys.argv[2]) if sys.argv[2] else None, "split": sys.argv[3] == "1", "deniedStatus": 302 if not sys.argv[1] else 401}; print(json.dumps({k: v for k, v in o.items() if v}))' \
    "$([ "$TOPOLOGY" = compose ] && echo "$FOUNDRY_HOST")" "$REFRESH_WAIT" "$SPLIT_COOKIE")"
  if [ "$TOPOLOGY" = compose ]; then
    compose_nginx "$name" "$dir" || rc=1
  else
    for i in $(seq 1 30); do
      python3 -I -c 'import sys,urllib.request; urllib.request.urlopen(sys.argv[1], timeout=2)' \
        "http://127.0.0.1:$PROXY_PORT/ping" 2>/dev/null && break
      [ "$i" -lt 30 ] || { rc=1; break; }
      sleep 1
    done
  fi
  if [ "$rc" -eq 0 ]; then
    IT_TRUSTED_PROXY_SECRET="$trusted_secret" python3 -I "$here/stub.py" signin "$PROXY_PORT" \
      "$ISSUER_PORT" "$pki/ca.crt" "$expect" "$options" >"$dir/signin.txt" 2>&1 || rc=$?
  fi
  docker logs "$PROXY" >"$dir/proxy.log" 2>&1 || true
  docker logs "$ISSUER" >"$dir/issuer.log" 2>&1 || true
  [ "$TOPOLOGY" = chart ] || docker logs "$NGINX" >"$dir/nginx.log" 2>&1 || true
  if [ "$rc" -eq 0 ]; then
    note "PASS $name: $(cat "$dir/signin.txt")"
  else
    note "FAIL $name: $(cat "$dir/signin.txt" 2>/dev/null || echo "the proxy did not start; see $dir/proxy.log")"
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
