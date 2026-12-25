#!/usr/bin/env bash
# Deploy the shipped Kubernetes quick start, examples/kubernetes-evaluation, to a throwaway kind
# cluster with the commands of docs/guides/getting-started-kubernetes.md: validate, lock, plan,
# deploy, verify, status, the port-forwards, drift and destroy.
#
# The only change to the example is the context name. The cluster has nothing installed, and its node
# pulls the images from their registries, as a basic cluster of a user would.
#
# Requirements: docker, kind, kubectl, curl, helm, python3, cargo (or BASTION_BIN). The cluster gets
# a unique name and is always deleted on exit. Environment:
#   BASTION_BIN           ferrum-bastion binary (default: cargo build --release)
#   BASTION_E2E_EXAMPLES  directory of the examples (default: this checkout's; a release build uses
#                         the extracted bundles archive)
#   BASTION_E2E_RESULTS   results file (default tests/e2e/cli/RESULTS-kind-example.md; "-" disables)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
EXAMPLES="${BASTION_E2E_EXAMPLES:-$ROOT/examples}"
RESULTS="${BASTION_E2E_RESULTS:-$ROOT/tests/e2e/cli/RESULTS-kind-example.md}"
CLUSTER="bastion-example-$(date +%s)-$$"
CTX="kind-$CLUSTER"
NS=ferrum-eval
# Same node image as tests/e2e/cli/kind.sh.
KIND_NODE_IMAGE="$(sed -n 's/^KIND_NODE_IMAGE="\(.*\)"$/\1/p' "$ROOT/tests/e2e/cli/kind.sh")"

log() { printf '[e2e-cli-kind-example] %s\n' "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }
for tool in docker kind kubectl helm python3 curl; do
  command -v "$tool" >/dev/null 2>&1 || { log "$tool is required"; exit 6; }
done
[ -n "$KIND_NODE_IMAGE" ] || die "tests/e2e/cli/kind.sh names no node image"
if [ -n "${BASTION_BIN:-}" ]; then
  bin="$BASTION_BIN"
else
  (cd "$ROOT" && cargo build --release --locked --quiet) || die "cargo build failed"
  bin="$ROOT/target/release/ferrum-bastion"
fi
[ -x "$bin" ] || die "no executable at $bin"

WORK="$(mktemp -d)"
# The CLI, kubectl and helm all read this file, so the caller's own kubeconfig stays out of it.
export KUBECONFIG="$WORK/kubeconfig"
forwards=()
steps=""
finish() {
  local rc=$? result=PASS pid
  [ "$rc" = 0 ] || result=FAIL
  for pid in ${forwards[@]+"${forwards[@]}"}; do kill "$pid" 2>/dev/null || true; done
  if [ "$rc" != 0 ]; then
    kubectl --context "$CTX" -n "$NS" get pods,svc,pvc -o wide >&2 2>/dev/null || true
    kubectl --context "$CTX" -n "$NS" get events --sort-by=.lastTimestamp 2>/dev/null | tail -30 >&2 || true
  fi
  kind delete cluster --name "$CLUSTER" >/dev/null 2>&1 || log "could not delete the kind cluster $CLUSTER"
  if [ "$RESULTS" != "-" ]; then
    {
      echo "# Shipped Kubernetes example on kind"
      echo
      echo "Written by \`tests/e2e/cli/kind-example.sh\` (real run; never edited by hand)."
      echo
      echo "- Date (UTC): $(date -u +%Y-%m-%dT%H:%M:%SZ)"
      echo "- Overall: $result"
      echo "- Host: $(uname -sr) $(uname -m); $(kind version)"
      echo "- Node image: \`$KIND_NODE_IMAGE\`"
      echo "- CLI: $("$bin" --version), checkout $(git -C "$ROOT" rev-parse --short=12 HEAD)"
      echo "- Examples: $([ -n "${BASTION_E2E_EXAMPLES:-}" ] && echo "of an extracted bundles archive" || echo "of the checkout")"
      echo "- Passed:${steps:- nothing}"
    } >"$RESULTS"
  fi
  rm -rf "$WORK"
  exit "$rc"
}
trap finish EXIT
done_step() { steps="$steps $1;"; log "ok: $1"; }

# bastion <args...>: run the CLI in the stack directory; its output is shown only on a failure.
bastion() {
  (cd "$WORK/stack" && "$bin" "$@") >"$WORK/out" 2>"$WORK/err" || {
    sed 's/^/  | /' "$WORK/err" "$WORK/out" | tail -60 >&2
    die "ferrum-bastion $*"
  }
}
# field <expression over d>: a value of the JSON document the last command printed.
field() { python3 -c 'import json, sys; d = json.load(open(sys.argv[1])); print(eval(sys.argv[2], {"d": d}))' "$WORK/out" "$1"; }
# forward <service> <local port>: the guide's port-forward, in the background until the script ends.
forward() {
  kubectl --context "$CTX" -n "$NS" port-forward "svc/$1" "$2:80" >"$WORK/$1.log" 2>&1 &
  forwards+=("$!")
}
# answers <port>: the HTTP status, once the forwarded service answers at all.
answers() {
  local code _
  for _ in $(seq 1 30); do
    code="$(curl -s -o /dev/null -m 5 -w '%{http_code}' "http://127.0.0.1:$1/" || true)"
    [ "$code" = 000 ] || { echo "$code"; return 0; }
    sleep 1
  done
  return 1
}

cp -R "$EXAMPLES/kubernetes-evaluation" "$WORK/stack"
stack="$WORK/stack/ferrum-stack.yaml"
[ "$(grep -c 'context: my-cluster' "$stack")" = 1 ] || die "the example does not name the context my-cluster exactly once"
sed "s/context: my-cluster/context: $CTX/" "$stack" >"$stack.new"
mv "$stack.new" "$stack"

log "creating the kind cluster $CLUSTER"
kind create cluster --name "$CLUSTER" --image "$KIND_NODE_IMAGE" --wait 180s >"$WORK/kind.log" 2>&1 \
  || { cat "$WORK/kind.log" >&2; die "kind create cluster"; }

bastion validate
bastion lock
bastion plan --env evaluation
done_step "validate, lock, plan"
bastion deploy --env evaluation
done_step "deploy (images pulled by the node)"
bastion verify --env evaluation -o json
[ "$(field 'd["ok"]')" = True ] || die "verify is not ok: $(cat "$WORK/out")"
bastion status --env evaluation -o json
releases="$(field '" ".join(sorted(r["name"] for t in d["targets"] for r in t["releases"] if r["status"] == "deployed"))')"
[ "$releases" = "ferrum-edge ferrum-foundry ferrum-postgres" ] || die "deployed releases: $releases"
done_step "verify, status"

forward ferrum-foundry 13000
forward ferrum-edge-ferrum-gateway 18000
foundry="$(answers 13000)" || die "Foundry does not answer: $(cat "$WORK/ferrum-foundry.log")"
[ "$foundry" -lt 500 ] || die "Foundry answers $foundry"
edge="$(answers 18000)" || die "Edge does not answer: $(cat "$WORK/ferrum-edge-ferrum-gateway.log")"
[ "$edge" = 404 ] || die "Edge without routes answers $edge, expected 404"
token="$(kubectl --context "$CTX" -n "$NS" get secret ferrum-foundry-credentials -o 'jsonpath={.data.bff-auth-token}' | wc -c)"
[ "$token" -gt 20 ] || die "the Secret ferrum-foundry-credentials has no bff-auth-token"
done_step "port-forwards (Foundry $foundry, Edge $edge), Foundry token"

bastion drift --env evaluation --fail-on-drift
done_step "drift clean"
bastion destroy --env evaluation --confirm evaluation --delete-data
phase="$(kubectl --context "$CTX" get namespace "$NS" -o 'jsonpath={.status.phase}' 2>/dev/null || echo gone)"
case "$phase" in gone|Terminating) ;; *) die "namespace $NS is still $phase after destroy --delete-data" ;; esac
done_step "destroy --delete-data"
log "the shipped example deploys to a basic cluster"
