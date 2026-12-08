#!/usr/bin/env bash
# Offline test of the helpers the real-cloud qualification runner (tests/qualification/cloud/run.sh)
# uses after a billable deploy: the probe's endpoint extraction and the teardown's empty-state check.
# A bug here only shows up after cloud resources exist, so it is tested without any cloud.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
run="$repo/tests/qualification/cloud/run.sh"
tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/bastion-qual-helpers.XXXXXX")
trap 'rm -rf -- "$tmpdir"' EXIT
fail=0

expect() { # name expected actual
  if [[ "$2" == "$3" ]]; then
    echo "ok: $1"
  else
    printf 'FAIL: %s\n  expected: %q\n  actual:   %q\n' "$1" "$2" "$3" >&2
    fail=1
  fi
}

# Outputs as ferrum-bastion records them (tofu output values, render contract section 5).
cat >"$tmpdir/fleet.json" <<'JSON'
{
  "gateway_endpoints": [
    {"name": "http", "address": "bq-1-nlb.elb.eu-west-1.amazonaws.com", "port": 80, "protocol": "tcp"},
    {"name": "https", "address": "bq-1-nlb.elb.eu-west-1.amazonaws.com", "port": 443, "protocol": "tcp"},
    {"name": "http", "address": "2001:db8::10", "port": 8000, "protocol": "tcp"}
  ],
  "database_url_secret_ref": {"sensitive": true}
}
JSON
expect "endpoints: http entries only, IPv6 bracketed" \
  "$(printf '%s\n' 'bq-1-nlb.elb.eu-west-1.amazonaws.com:80' '[2001:db8::10]:8000')" \
  "$("$run" endpoints "$tmpdir/fleet.json")"

echo '{"gateway_endpoints": []}' >"$tmpdir/none.json"
expect "endpoints: none reported" "" "$("$run" endpoints "$tmpdir/none.json")"

if "$run" endpoints "$tmpdir/missing.json" >/dev/null 2>&1; then
  echo "FAIL: endpoints: a missing outputs file must fail" >&2
  fail=1
else
  echo "ok: endpoints: missing outputs file fails"
fi

# `tofu show -json` documents: one with managed and data resources in a child module, one empty.
cat >"$tmpdir/state.json" <<'JSON'
{
  "format_version": "1.0",
  "values": {
    "root_module": {
      "resources": [{"address": "random_id.suffix", "mode": "managed"}],
      "child_modules": [{
        "address": "module.fleet",
        "resources": [
          {"address": "module.fleet.aws_lb.this", "mode": "managed"},
          {"address": "module.fleet.data.aws_ami.al2023", "mode": "data"}
        ]
      }]
    }
  }
}
JSON
expect "state-addresses: managed resources, child modules included" \
  "$(printf '%s\n' 'random_id.suffix' 'module.fleet.aws_lb.this')" \
  "$("$run" state-addresses "$tmpdir/state.json")"

echo '{"format_version": "1.0"}' >"$tmpdir/empty-state.json"
expect "state-addresses: empty state" "" "$("$run" state-addresses "$tmpdir/empty-state.json")"

# Round-48 Sol F2: `state-status` must distinguish an absent remote state object from a present
# empty state or a non-empty state.
: >"$tmpdir/pull-absent.json"
expect "state-status: absent state pull" "absent" \
  "$("$run" state-status "$tmpdir/pull-absent.json" "$tmpdir/empty-state.json")"
cat >"$tmpdir/pull-empty.json" <<'JSON'
{"version": 4, "terraform_version": "1.13.11", "serial": 2, "lineage": "0a507e81-37f7-3b32-1d6e-7655c8c5d9d0", "resources": []}
JSON
expect "state-status: present empty state" "empty" \
  "$("$run" state-status "$tmpdir/pull-empty.json" "$tmpdir/empty-state.json")"
expect "state-status: present non-empty state" "non-empty" \
  "$("$run" state-status "$tmpdir/pull-empty.json" "$tmpdir/state.json")"

# Round-47 Sol F3: `provision` must refuse a saved stack prepared for a different authorized
# region/provider/TTL/label or edited after `prepare`, before invoking ferrum-bastion.
stub_bastion="$tmpdir/stub-bastion"
cat >"$stub_bastion" <<'SH'
#!/usr/bin/env bash
echo "BASTION_SHOULD_NOT_RUN $*" >&2
exit 99
SH
chmod +x "$stub_bastion"
work_dir="$tmpdir/work"
mkdir -p "$work_dir"
printf 'apiVersion: bastion.ferrumedge.com/v1alpha1\n' >"$work_dir/ferrum-stack.yaml"
printf '{"lock": 1}\n' >"$work_dir/ferrum-stack.lock"
stack_sha=$(python3 -I -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$work_dir/ferrum-stack.yaml")
lock_sha=$(python3 -I -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$work_dir/ferrum-stack.lock")
cat >"$work_dir/prepare.json" <<JSON
{
  "backend": {
    "config": {
      "bucket": "qual-bucket-a",
      "key": "bastion-qualification/bq-12345.tfstate",
      "region": "eu-west-1"
    },
    "type": "s3"
  },
  "label": "bq-12345",
  "lockSha256": "$lock_sha",
  "provider": "aws",
  "region": "eu-west-1",
  "stackSha256": "$stack_sha",
  "ttl": "60"
}
JSON
out_err="$tmpdir/prov.err"
if QUAL_PROVIDER=aws QUAL_REGION=eu-west-2 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
   QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-2 for 60 minutes" \
   QUAL_WORK="$work_dir" QUAL_BASTION="$stub_bastion" \
   "$run" provision >"$out_err" 2>&1; then
  echo "FAIL: provision must reject region mismatch against prepare.json" >&2
  fail=1
elif grep -q 'BASTION_SHOULD_NOT_RUN' "$out_err"; then
  echo "FAIL: provision invoked bastion despite region mismatch" >&2
  fail=1
else
  echo "ok: provision: rejects region mismatch against prepare.json before calling bastion"
fi
# Round-49 Opus F2 / Sol F2: live OS flock lock blocks overlapping provision, and SIGKILLing the
# lock holder releases the kernel lock automatically so teardown is NEVER blocked by a stale lock.
lock_ready="$tmpdir/lock-ready"
python3 -I - "$work_dir/.qual.lock" "$lock_ready" <<'PY' &
import fcntl, os, sys, time
fd = os.open(sys.argv[1], os.O_CREAT | os.O_RDWR, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX)
os.ftruncate(fd, 0)
os.write(fd, f"{os.getpid()}\n".encode())
open(sys.argv[2], "w").write("locked\n")
time.sleep(60)
PY
lock_pid=$!
for _ in $(seq 1 50); do [ -f "$lock_ready" ] && break; sleep 0.1; done
if QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
   QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
   QUAL_WORK="$work_dir" QUAL_BASTION="$stub_bastion" \
   "$run" provision >"$out_err" 2>&1; then
  echo "FAIL: provision must fail while live process holds .qual.lock" >&2
  fail=1
elif grep -q 'BASTION_SHOULD_NOT_RUN' "$out_err"; then
  echo "FAIL: provision invoked bastion despite active .qual.lock" >&2
  fail=1
else
  echo "ok: provision: refuses overlapping operation while live process holds OS flock"
fi
kill -9 "$lock_pid" 2>/dev/null || true
wait "$lock_pid" 2>/dev/null || true
# Teardown after SIGKILL of lock holder must NOT be blocked by the leftover .qual.lock file.
if QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
   QUAL_WORK="$work_dir" QUAL_BASTION="$stub_bastion" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "ok: teardown: acquires OS flock cleanly after SIGKILLed lock holder"
else
  echo "FAIL: teardown was blocked after SIGKILLed lock holder: $(cat "$out_err")" >&2
  fail=1
fi

# Round-49 Opus F1 / Sol F1: recovery teardown must require expected prepare.json, verify backend
# match, and run read-only provider state lookup BEFORE invoking bastion destroy or tofu.
stub_bin="$tmpdir/bin"
mkdir -p "$stub_bin"
td_log="$tmpdir/td.log"
cat >"$stub_bin/aws" <<SH
#!/usr/bin/env bash
echo "aws \$*" >>"$td_log"
if [ "\${STUB_AWS_STATE:-absent}" = present ]; then
  echo '{"ContentLength": 128}'
  exit 0
fi
echo "An error occurred (404) when calling the HeadObject operation: Not Found" >&2
exit 254
SH
cat >"$stub_bin/tofu" <<SH
#!/usr/bin/env bash
echo "tofu \$*" >>"$td_log"
case "\$*" in
  *"init"*) exit 0 ;;
  *"state pull"*)
    echo '{"version":4,"terraform_version":"1.13.11","serial":2,"lineage":"abc-123","resources":[]}'
    exit 0 ;;
  *"show -json"*)
    echo '{"format_version":"1.0","values":{"root_module":{}}}'
    exit 0 ;;
esac
exit 0
SH
td_bastion="$tmpdir/td-bastion"
cat >"$td_bastion" <<SH
#!/usr/bin/env bash
echo "bastion \$*" >>"$td_log"
if [ "\${1:-}" = render ]; then
  out=""
  while [ \$# -gt 0 ]; do
    [ "\$1" = "--out" ] && { out="\$2"; shift 2; continue; }
    shift
  done
  mkdir -p "\$out/infrastructure/blueprints/aws-vm-fleet"
  : >"\$out/infrastructure/blueprints/aws-vm-fleet/backend.tf"
fi
echo '{"status":"succeeded"}'
exit 0
SH
chmod +x "$stub_bin/aws" "$stub_bin/tofu" "$td_bastion"
cp "$work_dir/prepare.json" "$tmpdir/expected-match.json"
sed 's/qual-bucket-a/qual-bucket-orig/' "$work_dir/prepare.json" >"$tmpdir/expected-diff.json"

# 1) mode=teardown without QUAL_EXPECTED_PREPARE_JSON must fail closed before touching aws/bastion/tofu.
: >"$td_log"
if PATH="$stub_bin:$PATH" QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: mode=teardown must require QUAL_EXPECTED_PREPARE_JSON" >&2
  fail=1
elif [ -s "$td_log" ]; then
  echo "FAIL: mode=teardown ran external tools without QUAL_EXPECTED_PREPARE_JSON: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: teardown: mode=teardown requires QUAL_EXPECTED_PREPARE_JSON"
fi

# 2) mode=teardown with mismatched backend bucket must fail BEFORE aws/bastion/tofu.
: >"$td_log"
if PATH="$stub_bin:$PATH" QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   QUAL_EXPECTED_PREPARE_JSON="$tmpdir/expected-diff.json" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: mode=teardown must reject mismatched backend bucket" >&2
  fail=1
elif [ -s "$td_log" ]; then
  echo "FAIL: mode=teardown ran external tools despite backend mismatch: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: teardown: rejects mismatched backend locator before calling aws/bastion/tofu"
fi

# 3) Absent remote state object must fail as UNVERIFIED BEFORE bastion destroy or tofu runs.
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=absent QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   QUAL_EXPECTED_PREPARE_JSON="$tmpdir/expected-match.json" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: teardown must fail as UNVERIFIED when remote state object is absent" >&2
  fail=1
elif grep -qE '^(bastion|tofu) ' "$td_log"; then
  echo "FAIL: teardown invoked bastion/tofu despite absent remote state: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: teardown: absent remote state fails UNVERIFIED before calling bastion destroy or tofu"
fi

# 4) Present remote state object + verified empty state after destroy succeeds.
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   QUAL_EXPECTED_PREPARE_JSON="$tmpdir/expected-match.json" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "ok: teardown: verified present state + clean destroy succeeds"
else
  echo "FAIL: teardown failed with present state and empty post-destroy state: $(cat "$out_err")" >&2
  fail=1
fi

# Also refuse when stack file was modified after prepare.json was written.
printf '# tampered\n' >>"$work_dir/ferrum-stack.yaml"
if QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
   QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
   QUAL_WORK="$work_dir" QUAL_BASTION="$stub_bastion" \
   "$run" provision >"$out_err" 2>&1; then
  echo "FAIL: provision must reject stack digest mismatch against prepare.json" >&2
  fail=1
elif grep -q 'BASTION_SHOULD_NOT_RUN' "$out_err"; then
  echo "FAIL: provision invoked bastion despite stack digest mismatch" >&2
  fail=1
else
  echo "ok: provision: rejects stack digest mismatch against prepare.json before calling bastion"
fi

exit "$fail"
