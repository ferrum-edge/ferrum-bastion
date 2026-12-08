#!/usr/bin/env bash
# Real-cloud qualification of a Bastion VM-fleet blueprint (docs/qualification/README.md).
#
# This script creates BILLABLE cloud resources. It is meant to run only from the manually
# dispatched .github/workflows/cloud-qualification.yml, which gates it behind an authorization
# phrase, a protected GitHub environment with required reviewers, OIDC credentials and a hard
# time limit. Running it by hand requires the same authorization phrase.
#
# Usage: run.sh authorize | prepare | provision | probe | deploy | teardown | record
#        run.sh endpoints <outputs.json> | state-addresses <tofu show -json file>   (offline helpers)
#
# Environment (all non-secret identifiers; credentials come from the ambient OIDC session):
#   QUAL_PROVIDER        aws | azure | gcp
#   QUAL_REGION          cloud region (for example eu-west-1, westeurope, europe-west1)
#   QUAL_TTL_MINUTES     30 | 60 | 90 | 120
#   QUAL_AUTHORIZATION   must equal: I authorize billable <provider> resources in <region> for <ttl> minutes
#   QUAL_RUN_LABEL       unique run label, [a-z0-9-], at most 20 characters (for example bq-<run id>)
#   QUAL_WORK            work directory (default tests/qualification/cloud/.work/<label>)
#   QUAL_BASTION         ferrum-bastion binary (default: on PATH)
#   aws:   QUAL_STATE_BUCKET, QUAL_STATE_REGION
#   azure: QUAL_STATE_RESOURCE_GROUP, QUAL_STATE_ACCOUNT, QUAL_STATE_CONTAINER (ARM_* for OIDC)
#   gcp:   QUAL_STATE_BUCKET, QUAL_PROJECT_ID
#   QUAL_CLIENT_CIDR     proxy ingress CIDR (default: this machine's public IPv4 address /32,
#                        from https://checkip.amazonaws.com)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
PROVIDER="${QUAL_PROVIDER:-}"
REGION="${QUAL_REGION:-}"
TTL="${QUAL_TTL_MINUTES:-}"
LABEL="${QUAL_RUN_LABEL:-}"
WORK="${QUAL_WORK:-$HERE/.work/$LABEL}"
BASTION="${QUAL_BASTION:-ferrum-bastion}"
ENV_NAME=qual
STEPS="$WORK/steps.tsv"

log() { printf '[cloud-qualification] %s\n' "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }

check_inputs() {
  case "$PROVIDER" in aws|azure|gcp) ;; *) die "QUAL_PROVIDER must be aws, azure or gcp" ;; esac
  [[ "$REGION" =~ ^[a-z][a-z0-9-]{2,30}$ ]] || die "QUAL_REGION is not a region name"
  case "$TTL" in 30|60|90|120) ;; *) die "QUAL_TTL_MINUTES must be 30, 60, 90 or 120" ;; esac
  [[ "$LABEL" =~ ^[a-z][a-z0-9-]{2,19}$ ]] || die "QUAL_RUN_LABEL must match ^[a-z][a-z0-9-]{2,19}$"
}

# step NAME CMD...: run a command, record its exit code and wall clock in steps.tsv.
step() {
  local name=$1 start end rc=0
  shift
  start=$(date +%s)
  "$@" || rc=$?
  end=$(date +%s)
  printf '%s\t%s\t%s\n' "$name" "$rc" "$((end - start))" >>"$STEPS"
  return "$rc"
}

bastion() { (cd "$WORK" && "$BASTION" "$@"); }

# http_endpoints FILE: one host:port line per "http" entry of a blueprint outputs file (the
# gateway_endpoints list of the render contract, section 5). IPv6 addresses are bracketed.
http_endpoints() {
  python3 -I -c '
import json, sys
for e in json.load(open(sys.argv[1])).get("gateway_endpoints", []):
    if e.get("name") == "http":
        address, port = str(e["address"]), int(e["port"])
        host = "[" + address + "]" if ":" in address else address
        print(host + ":" + str(port))
' "$1"
}

# state_addresses FILE: the address of every managed resource in a `tofu show -json` document,
# child modules included.
state_addresses() {
  python3 -I -c '
import json, sys
def walk(m):
    for r in m.get("resources", []):
        if r.get("mode") == "managed":
            yield r["address"]
    for c in m.get("child_modules", []):
        yield from walk(c)
doc = json.load(open(sys.argv[1]))
print("\n".join(walk(doc.get("values", {}).get("root_module", {}))))
' "$1"
}

cmd_authorize() {
  check_inputs
  local want="I authorize billable $PROVIDER resources in $REGION for $TTL minutes"
  [ "${QUAL_AUTHORIZATION:-}" = "$want" ] || die "authorization phrase does not match; expected exactly: $want"
  log "authorized: $PROVIDER $REGION, ttl ${TTL}m, label $LABEL"
}

cmd_prepare() {
  check_inputs
  cmd_authorize
  mkdir -p "$WORK"
  chmod 0700 "$WORK"
  : >"$STEPS"
  local cidr="${QUAL_CLIENT_CIDR:-}"
  if [ -z "$cidr" ]; then
    local ip
    ip=$(curl -fsS --max-time 10 https://checkip.amazonaws.com | tr -d '[:space:]')
    [[ "$ip" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die "could not determine this machine's public IPv4 address"
    cidr="$ip/32"
  fi
  [[ "$cidr" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}/(2[4-9]|3[0-2])$ ]] || die "QUAL_CLIENT_CIDR must be an IPv4 /24 to /32"
  local expires
  expires=$(date -u -d "+${TTL} minutes" +%Y%m%dt%H%Mz 2>/dev/null || date -u -v "+${TTL}M" +%Y%m%dt%H%Mz)
  local ssh_pub=""
  if [ "$PROVIDER" = azure ]; then
    # Azure requires an SSH public key on Linux VMs; port 22 stays closed and the private half
    # is deleted at once, so nobody can log in.
    ssh-keygen -q -t ed25519 -N '' -C "$LABEL" -f "$WORK/ssh-key" >/dev/null
    ssh_pub=$(cat "$WORK/ssh-key.pub")
    rm -f "$WORK/ssh-key" "$WORK/ssh-key.pub"
  fi
  QUAL_CIDR="$cidr" QUAL_EXPIRES="$expires" QUAL_SSH_PUB="$ssh_pub" \
    python3 -I - "$HERE/stacks/$PROVIDER.yaml" "$WORK/ferrum-stack.yaml" <<'PY'
import json, os, re, sys
src, dst = sys.argv[1], sys.argv[2]
safe = re.compile(r"^[A-Za-z0-9._:/@+=-]{1,200}$")
def need(name):
    v = os.environ.get(name, "")
    if not safe.match(v):
        sys.exit(f"[cloud-qualification] FAIL: {name} is missing or has unexpected characters")
    return v
resources = (
    'version: "1"\n'
    "resource_counts:\n  proxies: 0\n  consumers: 0\n  plugin_configs: 0\n  upstreams: 0\n"
    "proxies: []\nconsumers: []\nplugin_configs: []\nupstreams: []\n"
)
os.makedirs(os.path.join(os.path.dirname(dst), "gateway"), exist_ok=True)
with open(os.path.join(os.path.dirname(dst), "gateway", "resources.yaml"), "w") as f:
    f.write(resources)
quoted = {"SSH_PUBLIC_KEY": os.environ.get("QUAL_SSH_PUB", "")}
plain = {
    "RUN_LABEL": need("QUAL_RUN_LABEL"), "REGION": need("QUAL_REGION"),
    "CLIENT_CIDR": need("QUAL_CIDR"), "EXPIRES": need("QUAL_EXPIRES"),
}
text = open(src).read()
for key, value in quoted.items():
    text = text.replace(f'"@{key}@"', json.dumps(value))
for key in sorted(set(re.findall(r"@([A-Z_]+)@", text))):
    value = plain.get(key)
    if value is None:
        value = need(f"QUAL_{key}")
    text = text.replace(f"@{key}@", value)
open(dst, "w").write(text)
PY
  step validate bastion validate
  step lock bastion lock
  write_prepare_binding
  log "prepared $WORK/ferrum-stack.yaml (ingress $cidr, expires $expires)"
}

file_sha256() {
  python3 -I -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$1"
}

write_prepare_binding() {
  local stack_sha lock_sha
  stack_sha=$(file_sha256 "$WORK/ferrum-stack.yaml")
  lock_sha=$(file_sha256 "$WORK/ferrum-stack.lock")
  python3 -I - "$WORK/prepare.json" "$PROVIDER" "$REGION" "$TTL" "$LABEL" "$stack_sha" "$lock_sha" <<'PY'
import json, sys
dst, provider, region, ttl, label, stack_sha, lock_sha = sys.argv[1:8]
with open(dst, "w") as f:
    json.dump({
        "provider": provider,
        "region": region,
        "ttl": ttl,
        "label": label,
        "stackSha256": stack_sha,
        "lockSha256": lock_sha,
    }, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

verify_prepare_binding() {
  [ -f "$WORK/ferrum-stack.yaml" ] || die "run prepare first"
  [ -f "$WORK/ferrum-stack.lock" ] || die "prepared lockfile missing; run prepare first"
  [ -f "$WORK/prepare.json" ] || die "prepared run binding ($WORK/prepare.json) missing; run prepare first"
  local stack_sha lock_sha
  stack_sha=$(file_sha256 "$WORK/ferrum-stack.yaml")
  lock_sha=$(file_sha256 "$WORK/ferrum-stack.lock")
  python3 -I - "$WORK/prepare.json" "$PROVIDER" "$REGION" "$TTL" "$LABEL" "$stack_sha" "$lock_sha" <<'PY'
import json, sys
src, provider, region, ttl, label, stack_sha, lock_sha = sys.argv[1:8]
try:
    meta = json.load(open(src))
except Exception as e:
    sys.exit(f"[cloud-qualification] FAIL: cannot read {src}: {e}")
expected = {
    "provider": provider,
    "region": region,
    "ttl": ttl,
    "label": label,
    "stackSha256": stack_sha,
    "lockSha256": lock_sha,
}
for k, want in expected.items():
    got = meta.get(k)
    if got != want:
        sys.exit(
            f"[cloud-qualification] FAIL: prepared stack in {src} does not match authorized run "
            f"({k}: prepared={got!r}, authorized={want!r}); re-run prepare"
        )
PY
}

cmd_provision() {
  cmd_authorize
  verify_prepare_binding
  step plan bastion plan --env "$ENV_NAME" -o json >"$WORK/plan.json"
  step provision bastion provision --env "$ENV_NAME" --yes --non-interactive --timeout 1800 -o json >"$WORK/provision.json"
}

cmd_deploy() {
  check_inputs
  verify_prepare_binding
  step deploy bastion deploy --env "$ENV_NAME" --yes --non-interactive --timeout 1800 -o json >"$WORK/deploy.json"
  step verify bastion verify --env "$ENV_NAME" --non-interactive -o json >"$WORK/verify.json"
}

# probe: an HTTP request to the blueprint's http gateway endpoint must get a complete HTTP response
# from Edge (404 is expected: the qualification resources document, gateway/resources.yaml, has no
# routes).
cmd_probe() {
  check_inputs
  local outputs
  outputs=$(find "$WORK/.bastion/outputs" -name 'fleet.json' -print -quit 2>/dev/null || true)
  [ -n "$outputs" ] || die "no blueprint outputs (provision did not finish)"
  local endpoints
  endpoints=$(http_endpoints "$outputs") || die "cannot read gateway endpoints from $outputs"
  [ -n "$endpoints" ] || die "the blueprint reported no HTTP gateway endpoint"
  local ep code deadline ok=1
  : >"$WORK/probe.txt"
  for ep in $endpoints; do
    deadline=$(( $(date +%s) + 900 ))
    code=000
    while [ "$(date +%s)" -lt "$deadline" ]; do
      curl_rc=0
      code=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 "http://$ep/bastion-qualification-probe" 2>/dev/null) || curl_rc=$?
      if [ "$curl_rc" -eq 0 ] && [ -n "$code" ] && [ "$code" != 000 ]; then
        break
      fi
      code=000
      sleep 15
    done
    printf 'http://%s/bastion-qualification-probe -> HTTP %s\n' "$ep" "$code" | tee -a "$WORK/probe.txt" >&2
    [ "$code" = 000 ] && ok=0
  done
  printf 'probe\t%s\t0\n' "$([ "$ok" = 1 ] && echo 0 || echo 1)" >>"$STEPS"
  [ "$ok" = 1 ] || die "no HTTP answer from at least one gateway endpoint within 15 minutes"
}

# teardown: destroy everything the run created, then prove the state is empty. Runs even when
# prepare or deploy failed half way.
cmd_teardown() {
  check_inputs
  [ -f "$WORK/ferrum-stack.yaml" ] || die "no stack in $WORK; regenerate it with prepare (same label) before teardown"
  local rc=0
  step destroy bastion destroy --env "$ENV_NAME" --confirm "$ENV_NAME" --delete-data --non-interactive \
    --timeout 1800 -o json >"$WORK/destroy.json" || rc=$?
  # destroy removes its rendered copy on success, so read the remote state through a fresh render.
  rm -rf "$WORK/state-check"
  bastion render --env "$ENV_NAME" --out "$WORK/state-check" >/dev/null
  local wd left
  wd=$(dirname "$(find "$WORK/state-check" -path '*infrastructure/blueprints/*' -name backend.tf -print -quit)")
  [ -d "$wd" ] || die "rendered blueprint not found under $WORK/state-check"
  tofu -chdir="$wd" init -input=false >"$WORK/state-init.log" 2>&1 || die "tofu init for the state check failed (see state-init.log)"
  tofu -chdir="$wd" show -json >"$WORK/state-after-destroy.json" 2>"$WORK/state-show.err" \
    || die "tofu show failed for the state check (see state-show.err)"
  left=$(state_addresses "$WORK/state-after-destroy.json") || die "cannot read the state document for the state check"
  # The state document can hold resource attributes; keep only the addresses.
  rm -f "$WORK/state-after-destroy.json"
  if [ -n "$left" ]; then
    printf '%s\n' "$left" >"$WORK/state-left.txt"
    printf 'state-empty\t1\t0\n' >>"$STEPS"
    die "managed resources remain in state after destroy (see state-left.txt); charges continue until deleted — re-run cloud-qualification with mode=teardown and run_label=$LABEL or remove resources labelled bastion-qualification=$LABEL manually (see docs/qualification/README.md)"
  fi
  printf 'state-empty\t0\t0\n' >>"$STEPS"
  [ "$rc" = 0 ] || die "ferrum-bastion destroy exited $rc; verify no billable resources remain and re-run cloud-qualification with mode=teardown and run_label=$LABEL if needed (see docs/qualification/README.md)"
  log "teardown complete: no managed resources left in state"
}

# record: a dated qualification record (docs/qualification/README.md) from what this run wrote.
cmd_record() {
  check_inputs
  local out="$WORK/record.md" commit lock
  commit=$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)
  lock=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("lockDigest",""))' "$WORK/plan.json" 2>/dev/null || true)
  # shellcheck disable=SC2016 # backticks are Markdown, not command substitution
  {
    printf '# Cloud qualification run %s\n\n' "$LABEL"
    printf '| Field | Value |\n|---|---|\n'
    printf '| Date (UTC) | %s |\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf '| Bastion commit | `%s` |\n' "$commit"
    printf '| ferrum-bastion | %s |\n' "$("$BASTION" --version 2>/dev/null || echo unknown)"
    printf '| Provider / region | %s / %s |\n' "$PROVIDER" "$REGION"
    printf '| Blueprint | %s |\n' "$(grep -m1 'blueprint:' "$HERE/stacks/$PROVIDER.yaml" | awk '{print $2}')"
    printf '| Lock digest | `%s` |\n' "${lock:-unknown}"
    printf '| tofu | %s |\n\n' "$(tofu version 2>/dev/null | head -n1 || echo unknown)"
    printf '| Step | Exit | Seconds |\n|---|---|---|\n'
    [ -f "$STEPS" ] && awk -F'\t' '{ printf "| %s | %s | %s |\n", $1, $2, $3 }' "$STEPS"
    printf '\n## Probe\n\n```\n'
    [ -f "$WORK/probe.txt" ] && cat "$WORK/probe.txt"
    printf '```\n'
  } >"$out"
  log "record written to $out"
}

case "${1:-}" in
  authorize) cmd_authorize ;;
  prepare) cmd_prepare ;;
  provision) cmd_provision ;;
  deploy) cmd_deploy ;;
  probe) cmd_probe ;;
  teardown) cmd_teardown ;;
  record) cmd_record ;;
  # Offline helpers (no cloud access), exercised by tests/unit/qualification_helpers.sh.
  endpoints) [ "$#" -eq 2 ] || { echo "usage: $0 endpoints <outputs.json>" >&2; exit 2; }; http_endpoints "$2" ;;
  state-addresses) [ "$#" -eq 2 ] || { echo "usage: $0 state-addresses <tofu show -json file>" >&2; exit 2; }; state_addresses "$2" ;;
  *) echo "usage: $0 authorize|prepare|provision|probe|deploy|teardown|record" >&2; exit 2 ;;
esac
