#!/usr/bin/env bash
# Integration test for integrations/migration/onboard.sh on the bundled upstream examples
# (tests/fixtures of the current suite's ferrum-migration release; examples/README.md lists them as the
# examples). Versions, commits and images come from the catalog's current suite.
#
#   tests/integration/migration/run.sh --migration-checkout <ferrum-migration checkout at the suite's tag>
#
# Requires: docker, curl, openssl, the suite's ferrum-migrate on PATH (or FERRUM_MIGRATE), the Edge image of
# catalog/products/edge.yaml. Optional: ANVIL_BIN (the suite's Anvil CLI) for the Anvil acceptance case;
# PYTHON_JSONSCHEMA (a Python with jsonschema + PyYAML) for the stack-schema check.
#
# Cases (real containers, everything bound to 127.0.0.1, all removed on exit):
#   A  NGINX example, steps 1-8, direct-container path, backends simulated at the addresses the example
#      names (10.0.0.11/12:8080, uploads.internal:9000) on a throwaway Docker network -> expect exit 0
#   B  NGINX example, same, but backends unreachable -> expect exit 7 (acceptance fails honestly)
#   C  Kong example (contains refused routes) without --accept-review-required -> expect exit 4, no deploy
#   D  env-precedence evidence: validate WITHOUT ferrum.env runs in database mode (fails), and the
#      evaluation container of case A logs the plaintext listener as disabled
#   E  generated ferrum-stack.yaml validates against schemas/ferrum-stack.v1alpha1.schema.json
#   F  the source files are unchanged (sha256)
#   G  (ANVIL_BIN set) case A with --acceptance anvil
#   H  Kong example WITH --accept-review-required, plaintext listener, host-based route, refused route;
#      backends simulated by Docker network aliases -> expect exit 0, refused placeholder answers 503
#   I  hand-off to GitForgeOps: `gitforgeops import --from-file` of case A's resources.yaml into a scratch
#      resource tree, then `gitforgeops validate` on it (the suite's GitForgeOps image, --network none)
#      passes, as for the Traefik examples; Envoy, Istio and Kong import, then fail validate on retry.backoff
#      with GitForgeOps 1.0.1 (GitForgeOps #800, fixed in 1.1.0) and pass with later releases
#   J  (BASTION_BIN set) Kong example through `--deploy-via bastion`: ferrum-bastion lock + deploy of the
#      generated stack, curl acceptance through Edge, teardown with ferrum-bastion destroy. The stub
#      backends are not on the Bastion project network, so the two routes that need them answer 502 and
#      the run exits 7 (acceptance failed) by design; the other three routes pass
#   N  (ANVIL_BIN set) case H with --acceptance anvil: the refused placeholder is still probed (503)
#   O  (ANVIL_BIN set) two hosts sharing one path, the second backend closed: exit 7, both hosts probed;
#      control with both backends healthy: exit 0
#   P  (ANVIL_BIN set) Traefik example whose only route is a refused placeholder, --acceptance anvil:
#      empty suite, Anvil not run, the placeholder answers 503, exit 0
#   Q  HTTPS-only Kong routes whose source names no certificate (issue #42): the evaluation adds private
#      certificate paths, keeps plaintext off and passes curl acceptance over HTTPS, with a generated
#      certificate and with --tls-only plus a supplied --tls-cert/--tls-key/--tls-ca
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
readonly here repo
onboard="$repo/integrations/migration/onboard.sh"
# shellcheck source=tests/lib/suite-pins.sh
. "$repo/tests/lib/suite-pins.sh"
migration_version="$(suite_version "$repo" migration)"
migration_commit="$(suite_commit "$repo" migration)"
gfo_version="$(suite_version "$repo" gitforgeops)"
gfo_image="docker.io/ferrumedge/ferrum-edge-git-forge-ops@$(suite_image_digest "$repo" gitforgeops)"
readonly migration_version migration_commit gfo_version gfo_image
# Stub backend image (digest-pinned): python:3.13-alpine.
readonly STUB_IMAGE="python:3.13-alpine@sha256:7984cf56ceaddebe4fefeb75d64000b9f45d8b77b11a09b24524da6cdc3af0c8"
readonly STUB_UID="65532:65532"
readonly NET="bastion-mig-it-backends"

checkout=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --migration-checkout) checkout="$2"; shift 2 ;;
    *) echo "usage: run.sh --migration-checkout DIR" >&2; exit 2 ;;
  esac
done
[ -d "$checkout/tests/fixtures/nginx" ] || { echo "run.sh: --migration-checkout must be a ferrum-migration v$migration_version checkout" >&2; exit 2; }
# The fixtures are the ones of the suite's release: its commit is checked out and they are unmodified.
[ "$(git -C "$checkout" rev-parse HEAD)" = "$migration_commit" ] \
  || { echo "run.sh: $checkout is not at $migration_commit (ferrum-migration v$migration_version)" >&2; exit 2; }
[ -z "$(git -C "$checkout" status --porcelain -- tests/fixtures)" ] \
  || { echo "run.sh: tests/fixtures in $checkout differ from the release commit" >&2; exit 2; }

mkdir -p "$here/.work"
work="$(mktemp -d "$here/.work/run.XXXXXX")"   # per-invocation under the repository: Docker Desktop does not share every temp directory
results="$work/results.txt"
: >"$results"
failures=0
note() { printf '%s\n' "$*" | tee -a "$results"; }
expect_true() {  # expect_true <case> <text> <command...>
  local c="$1" t="$2"; shift 2
  if "$@"; then note "PASS $c: $t"; else note "FAIL $c: $t"; failures=$((failures + 1)); fi
}
check() {  # check <case> <expected> <actual> <text>
  if [ "$2" = "$3" ]; then note "PASS $1: $4 (expected $2, got $3)"; else note "FAIL $1: $4 (expected $2, got $3)"; failures=$((failures + 1)); fi
}

lacks() { [ -r "$2" ] && ! grep -q -- "$1" "$2"; }  # a file that cannot be read proves nothing
# The plan says, in whatever words around it, that GitForgeOps v1.0.1 rejects retry policies (lines joined first).
warns_of_retry() { tr -s '\n ' '  ' <"$1" | grep -Eq 'GitForgeOps v1\.0\.1 [^.]*rejects?([^a-z]|$)'; }
lacks_retry_warning() { [ -s "$1" ] && [ -r "$1" ] && ! warns_of_retry "$1"; }
shasum256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

foreign_cid=""
created_net_id=""
created_stub_cids=()
cleanup() {
  for n in it-a it-b it-g it-h it-j it-l1 it-l2 it-m it-n it-o it-o2 it-p it-q it-q2; do
    if [ -f "$work/$n/.ferrum-migration-onboarding" ] && {
      [ -s "$work/$n/05-evaluation/container.id" ] ||
      [ -s "$work/$n/05-evaluation/network.id" ] ||
      { [ -f "$work/$n/05-evaluation/deploy-path.txt" ] && grep -qx bastion "$work/$n/05-evaluation/deploy-path.txt" && [ -d "$work/$n/05-evaluation/.bastion/deployments" ]; }
    }; then
      "$onboard" --teardown --name "$n" --workdir "$work/$n" >/dev/null 2>&1 || true
    fi
  done
  if [ -n "$foreign_cid" ]; then
    docker rm -f "$foreign_cid" >/dev/null 2>&1 || true
  fi
  for cid in "${created_stub_cids[@]+"${created_stub_cids[@]}"}"; do
    [ -n "$cid" ] && docker rm -f "$cid" >/dev/null 2>&1 || true
  done
  if [ -n "$created_net_id" ]; then
    docker network rm "$created_net_id" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

nginx_src="$checkout/tests/fixtures/nginx/nginx.conf"
kong_src="$checkout/tests/fixtures/kong/kong.yaml"
# Copy the fixtures so the checkout is never touched; the copies are the "source configuration".
cp "$nginx_src" "$work/nginx.conf"; cp "$kong_src" "$work/kong.yaml"
note "INFO fixtures: ferrum-migration v$migration_version at $migration_commit"
nginx_sha="$(shasum256 "$work/nginx.conf")"; kong_sha="$(shasum256 "$work/kong.yaml")"

note "ferrum-migrate: $("${FERRUM_MIGRATE:-ferrum-migrate}" --version)"
note "docker: $(docker version --format '{{.Server.Version}} {{.Server.Os}}/{{.Server.Arch}}')"

# --- simulated backends at the addresses the NGINX example names -----------------------------------
created_net_id="$(docker network create --driver bridge --subnet 10.0.0.0/24 --label com.ferrumedge.bastion.purpose=integration-test "$NET")"
stub() {  # stub <name> <ip-or-empty> <aliases (space separated) or empty> <port>
  local args=(--network "$NET") a cid
  [ -n "$2" ] && args+=(--ip "$2")
  for a in $3; do args+=(--network-alias "$a"); done
  cid="$(docker run -d --name "$1" "${args[@]}" --read-only --cap-drop ALL --security-opt no-new-privileges --user 65532:65532 \
    -e "NAME=$1" -e "PORT=$4" "$STUB_IMAGE" python -I -c '
import http.server, json, os
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"backend": os.environ["NAME"], "path": self.path}).encode()
        self.send_response(200); self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("0.0.0.0", int(os.environ["PORT"])), H).serve_forever()')"
  created_stub_cids+=("$cid")
}
stub bastion-mig-it-app1 10.0.0.11 "" 8080
stub bastion-mig-it-app2 10.0.0.12 "" 8080
stub bastion-mig-it-uploads "" uploads.internal 9000
# Kong example backends (tests/fixtures/kong/kong.yaml): orders/catalog on 8080, legacy on 9000.
stub bastion-mig-it-kong8080 "" "orders.internal catalog-a.internal catalog-b.internal" 8080
stub bastion-mig-it-kong9000 "" legacy.internal 9000
# HTTPS-only Kong routes (case Q).
stub bastion-mig-it-https8080 "" "blue.internal green.internal" 8080

run_case() {  # run_case <name> <log> <args...>; prints exit code
  local n="$1" logf="$2"; shift 2
  set +e
  "$onboard" --name "$n" --workdir "$work/$n" "$@" >"$logf" 2>&1
  local rc=$?
  set -e
  echo "$rc"
}

# --- case A ------------------------------------------------------------------------------------------
rc="$(run_case it-a "$work/case-a.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
  --acceptance curl --eval-network "$NET" --http-port 18180 --https-port 18543)"
check A 0 "$rc" "NGINX example: steps 1-8, direct container, curl acceptance with simulated backends"
for f in 01-inspect/check-report.json 02-convert/migration-report.json 02-convert/migration-report.md \
         02-convert/resources.yaml 02-convert/ferrum.conf 03-config/ferrum.env 04-validate/validate.log \
         05-evaluation/ferrum-stack.yaml 06-acceptance/results.tsv cutover-plan.md rollback.md onboarding-summary.md; do
  expect_true A "wrote $f" test -s "$work/it-a/$f"
done
expect_true A "cutover plan has human approval gates" grep -q 'REQUIRES HUMAN APPROVAL' "$work/it-a/cutover-plan.md"
expect_true A "cutover plan requires gitforgeops validate on this conversion's tree" \
  grep -q 'If GitForgeOps will own these gateway resources: .gitforgeops validate. passed on the tree imported from' "$work/it-a/cutover-plan.md"
expect_true A "cutover plan has no retry-policy warning for the NGINX example" \
  lacks 'This conversion has proxies with a retry policy' "$work/it-a/cutover-plan.md"
# Evaluation container still running at this point (no --teardown-after): published ports are loopback only.
ports="$(docker port it-a-mig-eval-edge 2>/dev/null | tr '\n' ' ')"
note "INFO A: published ports: $ports"
case "$ports" in *0.0.0.0*|*::*) note "FAIL A: a port is published beyond loopback"; failures=$((failures + 1)) ;; *) note "PASS A: loopback-only publishing" ;; esac
docker logs it-a-mig-eval-edge >"$work/it-a/05-evaluation/edge.log" 2>&1 || true

# --- case D ------------------------------------------------------------------------------------------
expect_true D "evaluation Edge logs the plaintext listener as disabled (FERRUM_PROXY_HTTP_PORT=0 from ferrum.conf held)" \
  grep -q 'plaintext HTTP proxy listener disabled' "$work/it-a/05-evaluation/edge.log"
image="$(docker inspect -f '{{.Config.Image}}' it-a-mig-eval-edge)"
note "INFO: Edge image used: $image"
set +e
docker run --rm --network none --read-only --user "$(id -u):$(id -g)" \
  -v "$work/it-a/02-convert/resources.yaml:/cfg/resources.yaml:ro" -v "$work/it-a/02-convert/ferrum.conf:/cfg/ferrum.conf:ro" \
  -v "$work/it-a/03-config/tls/eval.crt:/etc/nginx/tls/example.crt:ro" -v "$work/it-a/03-config/tls/eval.key:/etc/nginx/tls/example.key:ro" \
  "$image" validate --settings /cfg/ferrum.conf --spec /cfg/resources.yaml >"$work/case-d-no-env.log" 2>&1
d_rc=$?
set -e
check D 1 "$d_rc" "validate WITHOUT ferrum.env fails (image env FERRUM_MODE=database overrides ferrum.conf)"
expect_true D "the failure is the database-mode requirement" grep -Eq 'required in database/cp(/dp)? mode' "$work/case-d-no-env.log"
note "INFO D: $(grep -o '"message":"[^"]*"' "$work/case-d-no-env.log" | head -n1)"
"$onboard" --teardown --name it-a --workdir "$work/it-a" >/dev/null 2>&1 || true

# --- case B ------------------------------------------------------------------------------------------
rc="$(run_case it-b "$work/case-b.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
  --acceptance curl --http-port 18181 --https-port 18544 --teardown-after)"
check B 7 "$rc" "NGINX example with unreachable backends: acceptance fails (exit 7)"
note "INFO B: $(grep -c 'FAIL' "$work/it-b/06-acceptance/results.tsv" || true) FAIL rows; X-Gateway-Error tokens: $(cut -f8 "$work/it-b/06-acceptance/results.tsv" | grep -v -e '^-$' -e x-gateway-error | sort -u | tr '\n' ' ')"

# --- case C ------------------------------------------------------------------------------------------
rc="$(run_case it-c "$work/case-c.log" --from kong --input "$work/kong.yaml")"
check C 4 "$rc" "Kong example (refused route) stops at review required without --accept-review-required"
expect_true C "nothing validated or deployed after exit 4" test ! -d "$work/it-c/04-validate"

# --- case E ------------------------------------------------------------------------------------------
if [ -n "${PYTHON_JSONSCHEMA:-}" ]; then
  set +e
  "$PYTHON_JSONSCHEMA" -I -c '
import json, sys, yaml, jsonschema
schema = json.load(open(sys.argv[1])); doc = yaml.safe_load(open(sys.argv[2]))
jsonschema.Draft202012Validator(schema).validate(doc); print("valid")' \
    "$repo/schemas/ferrum-stack.v1alpha1.schema.json" "$work/it-a/05-evaluation/ferrum-stack.yaml" >"$work/case-e.log" 2>&1
  e_rc=$?
  set -e
  check E 0 "$e_rc" "ferrum-stack.yaml validates against schemas/ferrum-stack.v1alpha1.schema.json"
else
  note "SKIP E: set PYTHON_JSONSCHEMA to a Python with jsonschema and PyYAML"
fi

# --- case F ------------------------------------------------------------------------------------------
check F "$nginx_sha" "$(shasum256 "$work/nginx.conf")" "NGINX source unchanged"
check F "$kong_sha" "$(shasum256 "$work/kong.yaml")" "Kong source unchanged"

# --- case G ------------------------------------------------------------------------------------------
if [ -n "${ANVIL_BIN:-}" ]; then
  rc="$(run_case it-g "$work/case-g.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
    --acceptance anvil --eval-network "$NET" --http-port 18182 --https-port 18545 --teardown-after)"
  check G 0 "$rc" "NGINX example with Anvil acceptance (run-acceptance.sh, BASTION_ANVIL_OPENAPI)"
  expect_true G "the cutover plan names the Anvil version that ran" \
    grep -qF "$("$ANVIL_BIN" --version | head -n 1 | sed 's/^anvil /acceptance: Anvil /') via " "$work/it-g/cutover-plan.md"
else
  note "SKIP G: ANVIL_BIN not set"
fi

# --- case H ------------------------------------------------------------------------------------------
rc="$(run_case it-h "$work/case-h.log" --from kong --input "$work/kong.yaml" --accept-review-required \
  --deploy-via container --acceptance curl --eval-network "$NET" --http-port 18183 --https-port 18546 --teardown-after)"
check H 0 "$rc" "Kong example with --accept-review-required: plaintext listener, Host-based and refused routes"
expect_true H "refused placeholder kong-legacy-admin-refused answered 503" \
  grep -q "^kong-legacy-admin-refused$(printf '\t')refused.*PASS$(printf '\t')503" "$work/it-h/06-acceptance/results.tsv"
# GitForgeOps 1.0.1 rejects imported retry policies (#800); 1.1.0 fixed it. The plan must not repeat
# the 1.0.1 warning for a suite whose GitForgeOps accepts them (integrations/migration/onboard.sh).
if [ "$gfo_version" = 1.0.1 ]; then
  expect_true H "cutover plan names the Kong proxy whose retry policy GitForgeOps v1.0.1 rejects" \
    grep -q 'This conversion has proxies with a retry policy.* (kong-orders-api)' "$work/it-h/cutover-plan.md"
else
  expect_true H "cutover plan does not repeat the GitForgeOps v1.0.1 retry warning for v$gfo_version" \
    lacks_retry_warning "$work/it-h/cutover-plan.md"
fi
expect_true H "summary records review-required output accepted for evaluation only" \
  grep -q 'for evaluation only' "$work/it-h/onboarding-summary.md"
if [ -n "${PYTHON_JSONSCHEMA:-}" ]; then
  set +e
  "$PYTHON_JSONSCHEMA" -I -c '
import json, sys, yaml, jsonschema
jsonschema.Draft202012Validator(json.load(open(sys.argv[1]))).validate(yaml.safe_load(open(sys.argv[2])))' \
    "$repo/schemas/ferrum-stack.v1alpha1.schema.json" "$work/it-h/05-evaluation/ferrum-stack.yaml" >"$work/case-h-schema.log" 2>&1
  h_rc=$?
  set -e
  check H 0 "$h_rc" "Kong evaluation ferrum-stack.yaml validates against the stack schema"
fi
expect_true H "--eval-network is the only thing that rules out the ferrum-bastion path" \
  test "$(cat "$work/it-h/05-evaluation/expressible.txt")" = "no
--eval-network cannot be passed on to ferrum-bastion; only the evaluation container applies it"

# --- case I ------------------------------------------------------------------------------------------
mkdir -p "$work/gfo/repo/resources"
cp "$work/it-a/02-convert/resources.yaml" "$work/gfo/resources.yaml"
chmod 0644 "$work/gfo/resources.yaml"
gfo() { docker run --rm --network none --read-only --tmpfs /tmp --user "$(id -u):$(id -g)" -v "$work/gfo:/work" -w "$1" "$gfo_image" "${@:2}"; }
set +e
# Reviewed, not credentials: response_transformer rules[].key holds header names (strict-transport-security);
# request_termination headers.location holds redirect paths (/api/; ferrum-migration v1.4.0 writes them).
gfo /work import --from-file /work/resources.yaml --output-dir /work/tree \
  --allow-plaintext-plugin-config response_transformer --allow-plaintext-plugin-config request_termination \
  >"$work/case-i-import.log" 2>&1
i_rc=$?
set -e
check I 0 "$i_rc" "gitforgeops import --from-file turns the migrated resources.yaml into a resource tree"
note "INFO I: $(grep '^Imported:' "$work/case-i-import.log" || true)"
if [ "$i_rc" = 0 ]; then
  cp -R "$work/gfo/tree/ferrum" "$work/gfo/repo/resources/ferrum"
  set +e
  gfo /work/repo validate >"$work/case-i-validate.log" 2>&1
  i_rc=$?
  set -e
  check I 0 "$i_rc" "gitforgeops validate accepts the imported tree"
fi
# The other bundled examples. The Traefik ones validate. Envoy, Istio and Kong carry a retry policy:
# GitForgeOps v1.0.1 imports them but its validator rejects every proxy with `retry`
# (`retry.backoff: invalid type: map`, GitForgeOps #800, fixed in v1.1.0); the cutover plan and
# docs/migration/README.md say so. With a later GitForgeOps the same trees must validate, and that
# guidance must be revised with the suite (docs/guides/new-suite-release.md, section 6).
if [ "$gfo_version" = 1.0.1 ]; then retry_rc=1; else retry_rc=0; fi
# The Istio example names its backend CA /etc/certs/internal-ca.pem; validate reads that file.
openssl req -x509 -newkey rsa:2048 -nodes -keyout /dev/null -out "$work/internal-ca.pem" -days 30 \
  -subj /CN=bastion-it-internal-ca >/dev/null 2>&1
chmod 0644 "$work/internal-ca.pem"
for item in traefik/dynamic.toml:0 traefik/dynamic.yaml:0 "envoy/envoy.yaml:$retry_rc" "istio/istio.yaml:$retry_rc" "kong/kong.yaml:$retry_rc"; do
  ex="${item%:*}"; want="${item##*:}"
  pf="${ex%%/*}"
  gd="$work/gfo-$(printf '%s' "$ex" | tr '/.' '--')"
  mkdir -p "$gd/repo/resources"
  set +e
  "${FERRUM_MIGRATE:-ferrum-migrate}" convert --from "$pf" "$checkout/tests/fixtures/$ex" --out "$gd/export" >"$gd/convert.log" 2>&1
  c_rc=$?
  set -e
  check I 4 "$c_rc" "$ex example converts with review-required caveats"
  [ "$c_rc" = 4 ] || continue
  chmod 0644 "$gd/export/resources.yaml"
  set +e
  # request_transformer rules[].key holds header names (x-debug, x-gateway, x-internal-debug), reviewed: not credentials.
  # The bundle is for the Istio example: GitForgeOps 1.4.0 and earlier take the template $(client_ip) for a secret.
  docker run --rm --network none --read-only --tmpfs /tmp --user "$(id -u):$(id -g)" -v "$gd:/work" -w /work "$gfo_image" \
    import --from-file /work/export/resources.yaml --output-dir /work/tree \
    --allow-plaintext-plugin-config request_transformer --credential-bundle-output /work/bundle.json >"$gd/import.log" 2>&1
  i_rc=$?
  set -e
  check I 0 "$i_rc" "gitforgeops import --from-file accepts the $ex example"
  [ "$i_rc" = 0 ] || continue
  cp -R "$gd/tree/ferrum" "$gd/repo/resources/ferrum"
  set +e
  docker run --rm --network none --read-only --tmpfs /tmp --user "$(id -u):$(id -g)" -v "$gd:/work" \
    -v "$work/internal-ca.pem:/etc/certs/internal-ca.pem:ro" -w /work/repo "$gfo_image" \
    validate >"$gd/validate.log" 2>&1
  i_rc=$?
  set -e
  if [ "$want" = 0 ]; then
    check I 0 "$i_rc" "gitforgeops validate accepts the imported $ex tree"
  else
    check I 1 "$i_rc" "gitforgeops v$gfo_version validate rejects the imported $ex tree (known retry.backoff issue)"
    expect_true I "$ex validation fails on retry.backoff" grep -q 'retry.backoff: invalid type: map' "$gd/validate.log"
  fi
done

# --- case J ------------------------------------------------------------------------------------------
if [ -n "${BASTION_BIN:-}" ]; then
  mkdir -p "$work/bin"
  ln -sf "$BASTION_BIN" "$work/bin/ferrum-bastion"
  PATH="$work/bin:$PATH"
  export PATH
  rc="$(run_case it-j "$work/case-j.log" --from kong --input "$work/kong.yaml" --accept-review-required \
    --deploy-via bastion --acceptance curl --http-port 18184 --https-port 18547 --teardown-after)"
  check J 7 "$rc" "Kong example through ferrum-bastion: acceptance fails only where stub backends are absent"
  expect_true J "Kong settings are expressible by ferrum-stack.yaml, and step 5 used ferrum-bastion" \
    test "$(cat "$work/it-j/05-evaluation/expressible.txt" "$work/it-j/05-evaluation/deploy-path.txt")" = "yes
bastion"
  expect_true J "ferrum-bastion deploy log shows the compose project up" \
    grep -q 'compose project it-j-mig-eval is up' "$work/it-j/05-evaluation/bastion.log"
  tsv="$work/it-j/06-acceptance/results.tsv"
  expect_true J "kong-orders-api answered 401 through Edge (key-auth, no credentials)" \
    grep -q "^kong-orders-api$(printf '\t').*PASS$(printf '\t')401" "$tsv"
  expect_true J "refused placeholder kong-legacy-admin-refused answered 503" \
    grep -q "^kong-legacy-admin-refused$(printf '\t')refused.*PASS$(printf '\t')503" "$tsv"
  expect_true J "routes needing stub backends answered 502 connection_failure (not on the project network)" \
    test "$(grep -c "FAIL$(printf '\t')502$(printf '\t')connection_failure" "$tsv")" = 2
  expect_true J "teardown ran ferrum-bastion destroy" grep -q 'ferrum-bastion destroy: done' "$work/case-j.log"
  expect_true J "no container of the evaluation project is left" \
    test -z "$(docker ps -aq --filter label=com.docker.compose.project=it-j-mig-eval)"
else
  note "SKIP J: BASTION_BIN not set (Kong example through --deploy-via bastion)"
fi

# --- case K ------------------------------------------------------------------------------------------
# Foreign container sharing the evaluation container name must never be removed by onboard.sh.
foreign_cid="$(docker run -d --name it-k-mig-eval-edge --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges --user 65532:65532 "$STUB_IMAGE" python -I -c 'import time; time.sleep(300)')"
rc="$(run_case it-k "$work/case-k.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
  --acceptance curl --eval-network "$NET" --http-port 18185 --https-port 18548)"
check K 6 "$rc" "occupied foreign container name refuses deploy (exit 6) without removing it"
expect_true K "foreign container still exists with the same ID after failed onboard" \
  test "$(docker inspect -f '{{.Id}}' it-k-mig-eval-edge 2>/dev/null || true)" = "$foreign_cid"
"$onboard" --teardown --name it-k --workdir "$work/it-k" >/dev/null 2>&1 || true
expect_true K "foreign container still exists after --teardown" \
  test "$(docker inspect -f '{{.Id}}' it-k-mig-eval-edge 2>/dev/null || true)" = "$foreign_cid"
docker rm -f "$foreign_cid" >/dev/null 2>&1 || true
foreign_cid=""

# --- case L ------------------------------------------------------------------------------------------
# Mismatched --name with --replace against another evaluation's workdir must refuse (exit 2) without
# tearing down either evaluation or wiping the workdir.
rc="$(run_case it-l1 "$work/case-l1.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
  --acceptance curl --eval-network "$NET" --http-port 18186 --https-port 18549)"
check L 0 "$rc" "first evaluation it-l1 starts cleanly"
rc="$(run_case it-l2 "$work/case-l2.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
  --acceptance curl --eval-network "$NET" --http-port 18187 --https-port 18550)"
check L 0 "$rc" "second evaluation it-l2 starts cleanly"
l1_cid="$(head -n1 "$work/it-l1/05-evaluation/container.id")"
l2_cid="$(head -n1 "$work/it-l2/05-evaluation/container.id")"
set +e
"$onboard" --name it-l2 --workdir "$work/it-l1" --replace --from nginx --input "$work/nginx.conf" \
  --deploy-via container --acceptance curl --eval-network "$NET" --http-port 18188 --https-port 18551 \
  >"$work/case-l-mismatch.log" 2>&1
l_rc=$?
set -e
check L 2 "$l_rc" "mismatched --name/--workdir --replace refuses (exit 2)"
expect_true L "it-l2 container still running untouched after refused --replace" \
  test "$(docker inspect -f '{{.State.Running}}' "$l2_cid" 2>/dev/null || true)" = "true"
expect_true L "it-l1 container still running untouched after refused --replace" \
  test "$(docker inspect -f '{{.State.Running}}' "$l1_cid" 2>/dev/null || true)" = "true"
expect_true L "it-l1 workdir preserved after refused --replace" test -s "$work/it-l1/onboarding-summary.md"
"$onboard" --teardown --name it-l1 --workdir "$work/it-l1" >/dev/null 2>&1 || true
"$onboard" --teardown --name it-l2 --workdir "$work/it-l2" >/dev/null 2>&1 || true

# --- case M ------------------------------------------------------------------------------------------
# Legacy workdir (missing network.id): when an attached debugging container blocks bridge removal,
# teardown persists network.id BEFORE removing Edge and returns non-zero; after detaching the
# debugging container, a second teardown removes the bridge cleanly using persisted network.id.
rc="$(run_case it-m "$work/case-m.log" --from nginx --input "$work/nginx.conf" --deploy-via container \
  --acceptance curl --http-port 18189 --https-port 18552)"
check M 7 "$rc" "evaluation it-m starts on its own bridge (unreachable backends exit 7)"
m_net_id="$(head -n1 "$work/it-m/05-evaluation/network.id")"
rm -f "$work/it-m/05-evaluation/network.id"
dbg_cid="$(docker run -d --network "$m_net_id" --read-only --cap-drop ALL --security-opt no-new-privileges \
  --user "$STUB_UID" "$STUB_IMAGE" python -I -c 'import time; time.sleep(300)')"
created_stub_cids+=("$dbg_cid")
set +e
"$onboard" --teardown --name it-m --workdir "$work/it-m" >"$work/case-m-td1.log" 2>&1
m_td1_rc=$?
set -e
check M 6 "$m_td1_rc" "legacy teardown fails non-zero when attached container blocks bridge removal"
expect_true M "legacy teardown persisted verified network.id before removing Edge" \
  test "$(head -n1 "$work/it-m/05-evaluation/network.id" 2>/dev/null || true)" = "$m_net_id"
docker rm -f "$dbg_cid" >/dev/null 2>&1 || true
set +e
"$onboard" --teardown --name it-m --workdir "$work/it-m" >"$work/case-m-td2.log" 2>&1
m_td2_rc=$?
set -e
check M 0 "$m_td2_rc" "retry teardown succeeds after detaching extra container"
network_absent() { ! docker network inspect "$1" >/dev/null 2>&1; }
expect_true M "legacy bridge network removed on retry" network_absent "$m_net_id"

# --- cases N, O and P (Anvil) ---------------------------------------------------------------------------
# Anvil acceptance must still probe every route: refused placeholders have to answer exactly 503, and
# routes that share a path on different hosts each need their own result (issues #40 and #41).
one_row_per_route() {  # one_row_per_route <workdir>
  test "$(($(wc -l <"$1/06-acceptance/results.tsv") - 1))" = "$(wc -l <"$1/03-config/routes.list" | tr -d ' ')"
}
if [ -n "${ANVIL_BIN:-}" ]; then
  rc="$(run_case it-n "$work/case-n.log" --from kong --input "$work/kong.yaml" --accept-review-required \
    --deploy-via container --acceptance anvil --eval-network "$NET" --http-port 18190 --https-port 18553 --teardown-after)"
  check N 0 "$rc" "Kong example with Anvil acceptance"
  expect_true N "refused placeholder kong-legacy-admin-refused answered 503 under Anvil acceptance" \
    grep -q "^kong-legacy-admin-refused$(printf '\t')refused.*PASS$(printf '\t')503" "$work/it-n/06-acceptance/results.tsv"
  expect_true N "one results row per route" one_row_per_route "$work/it-n"
  # Two hosts on one path (green's backend port is closed: legacy.internal listens on 9000 only) and a
  # route on its own path, which still goes through Anvil.
  cat >"$work/shared-path.yaml" <<'EOF'
_format_version: "3.0"
services:
  - name: blue
    url: http://orders.internal:8080
    routes:
      - name: blue-orders
        hosts: [blue.example.test]
        paths: [/orders/]
        strip_path: false
  - name: green
    url: http://legacy.internal:8080
    routes:
      - name: green-orders
        hosts: [green.example.test]
        paths: [/orders/]
        strip_path: false
  - name: pay
    url: http://orders.internal:8080
    routes:
      - name: pay
        hosts: [pay.example.test]
        paths: [/pay/]
        strip_path: false
EOF
  rc="$(run_case it-o "$work/case-o.log" --from kong --input "$work/shared-path.yaml" --deploy-via container \
    --acceptance anvil --eval-network "$NET" --http-port 18191 --https-port 18554 --teardown-after)"
  check O 7 "$rc" "two hosts sharing a path with Anvil acceptance: the failing second host fails acceptance"
  expect_true O "blue host answered 200" \
    grep -q "^kong-blue-orders$(printf '\t').*PASS$(printf '\t')200" "$work/it-o/06-acceptance/results.tsv"
  expect_true O "green host was probed and failed with a 5xx" \
    grep -q "^kong-green-orders$(printf '\t').*FAIL$(printf '\t')5" "$work/it-o/06-acceptance/results.tsv"
  expect_true O "the route on its own path went through Anvil" \
    grep -q "^kong-pay$(printf '\t').*PASS$(printf '\t')200$(printf '\t')-$(printf '\t')anvil step" "$work/it-o/06-acceptance/results.tsv"
  expect_true O "one results row per route" one_row_per_route "$work/it-o"
  # Control: the same input with a healthy second backend passes, so case O's failure is green's own.
  sed 's|http://legacy.internal:8080|http://catalog-a.internal:8080|' "$work/shared-path.yaml" >"$work/shared-path-ok.yaml"
  rc="$(run_case it-o2 "$work/case-o2.log" --from kong --input "$work/shared-path-ok.yaml" --deploy-via container \
    --acceptance anvil --eval-network "$NET" --http-port 18193 --https-port 18556 --teardown-after)"
  check O 0 "$rc" "control: two hosts sharing a path, both backends healthy, pass with Anvil acceptance"
  expect_true O "control: green host answered 200" \
    grep -q "^kong-green-orders$(printf '\t').*PASS$(printf '\t')200" "$work/it-o2/06-acceptance/results.tsv"
  # Only a refused placeholder (default converter options): the suite is empty and Anvil must not run.
  cp "$checkout/tests/fixtures/traefik/dynamic.toml" "$work/dynamic.toml"
  rc="$(run_case it-p "$work/case-p.log" --from traefik --input "$work/dynamic.toml" --accept-review-required \
    --deploy-via container --acceptance anvil --eval-network "$NET" --http-port 18192 --https-port 18555 --teardown-after)"
  check P 0 "$rc" "Traefik example with only a refused placeholder and Anvil acceptance"
  expect_true P "refused placeholder traefik-api-refused answered 503" \
    grep -q "^traefik-api-refused$(printf '\t')refused.*PASS$(printf '\t')503" "$work/it-p/06-acceptance/results.tsv"
  expect_true P "Anvil was not run on the empty suite" test ! -e "$work/it-p/06-acceptance/anvil"
  expect_true P "one results row per route" one_row_per_route "$work/it-p"
else
  note "SKIP N, O, P: ANVIL_BIN not set"
fi

# --- case Q ------------------------------------------------------------------------------------------
# HTTPS-only Kong routes with no certificate in the source (issue #42): ferrum-migrate disables plaintext
# and leaves the certificate paths commented, so without evaluation paths there was no listener at all.
https_kong() {  # https_kong <file> <with protocols: yes|no>
  local svc
  printf "_format_version: '3.0'\nservices:\n" >"$1"
  for svc in blue green; do
    printf -- "- name: %s\n  url: http://%s.internal:8080\n  routes:\n  - name: %s-orders\n    hosts: [%s.example.test]\n    paths: [/orders/]\n    strip_path: false\n" \
      "$svc" "$svc" "$svc" "$svc" >>"$1"
    [ "$2" = yes ] && printf "    protocols: [https]\n" >>"$1"
  done
  return 0
}
https_kong "$work/kong-https.yaml" yes
https_kong "$work/kong-tls-only.yaml" no
rc="$(run_case it-q "$work/case-q.log" --from kong --input "$work/kong-https.yaml" --input-format yaml \
  --deploy-via container --acceptance curl --eval-network "$NET" --http-port 18194 --https-port 18557 --teardown-after)"
check Q 0 "$rc" "HTTPS-only Kong routes, generated evaluation certificate"
expect_true Q "plaintext stays off" grep -qx 'http_enabled=false' "$work/it-q/03-config/listeners.txt"
expect_true Q "HTTPS listener enabled" grep -qx 'https_enabled=true' "$work/it-q/03-config/listeners.txt"
expect_true Q "evaluation certificate paths added to 03-config/ferrum.conf only" \
  grep -qx 'FERRUM_FRONTEND_TLS_CERT_PATH=/cfg/eval.crt' "$work/it-q/03-config/ferrum.conf"
expect_true Q "02-convert/ferrum.conf is unchanged" \
  bash -c "! grep -q '^FERRUM_FRONTEND_TLS_CERT_PATH' '$work/it-q/02-convert/ferrum.conf'"
expect_true Q "both host routes answered 200 over HTTPS" \
  test "$(grep -c "^kong-\(blue\|green\)-orders$(printf '\t').*PASS$(printf '\t')200" "$work/it-q/06-acceptance/results.tsv")" = 2
mkdir -p "$work/q-tls"
(
  cd "$work/q-tls"
  umask 077
  openssl req -x509 -new -newkey rsa:2048 -nodes -sha256 -days 1 -keyout ca.key -out ca.crt -subj "/CN=it-q CA" >/dev/null 2>&1
  openssl req -new -newkey rsa:2048 -nodes -sha256 -keyout leaf.key -out leaf.csr -subj "/CN=it-q" >/dev/null 2>&1
  printf 'basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1,DNS:blue.example.test,DNS:green.example.test\n' >leaf.ext
  openssl x509 -req -in leaf.csr -CA ca.crt -CAkey ca.key -CAcreateserial -sha256 -days 1 -extfile leaf.ext -out leaf.crt >/dev/null 2>&1
)
rc="$(run_case it-q2 "$work/case-q2.log" --from kong --input "$work/kong-tls-only.yaml" --input-format yaml --tls-only \
  --tls-cert "$work/q-tls/leaf.crt" --tls-key "$work/q-tls/leaf.key" --tls-ca "$work/q-tls/ca.crt" \
  --deploy-via container --acceptance curl --eval-network "$NET" --http-port 18195 --https-port 18558 --teardown-after)"
check Q 0 "$rc" "--tls-only Kong routes with a supplied certificate"
expect_true Q "the supplied certificate is the one evaluated" cmp -s "$work/q-tls/leaf.crt" "$work/it-q2/03-config/tls/eval.crt"
expect_true Q "plaintext stays off with --tls-only" grep -qx 'http_enabled=false' "$work/it-q2/03-config/listeners.txt"

note "failures: $failures"
[ "$failures" -eq 0 ]
