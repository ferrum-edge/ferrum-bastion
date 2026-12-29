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
# Round-50 Opus F1 / Sol F1 + Sol F2 + Sol F3 + Sol F4:
# Setup stubs for aws, tofu, and bastion (including a blocking provision stub that catches SIGINT).
stub_bin="$tmpdir/bin"
mkdir -p "$stub_bin"
td_log="$tmpdir/td.log"
cat >"$stub_bin/aws" <<SH
#!/usr/bin/env bash
echo "aws \$*" >>"$td_log"
if [ "\${STUB_AWS_STATE:-absent}" = error ]; then
  echo "An error occurred (403) when calling the HeadObject operation: Forbidden" >&2
  exit 254
fi
if [ "\${STUB_AWS_STATE:-absent}" = present ]; then
  echo '{"ContentLength": 128}'
  exit 0
fi
echo "An error occurred (404) when calling the HeadObject operation: Not Found" >&2
exit 254
SH
cat >"$stub_bin/tofu" <<SH
#!/usr/bin/env bash
echo "tofu \$* [WS=\${TF_WORKSPACE:-} DATA=\${TF_DATA_DIR:-} CLI=\${TF_CLI_ARGS:-}]" >>"$td_log"
if [ "\${TF_WORKSPACE:-}" != "default" ] || [ -n "\${TF_DATA_DIR:-}" ] || [ -n "\${TF_CLI_ARGS:-}" ] || [ -n "\${TF_CLI_ARGS_init:-}" ]; then
  echo "UNSANITIZED_TF_ENV" >&2
  exit 97
fi
case "\$*" in
  *"init"*) exit 0 ;;
  *"state pull"*)
    [ "\${STUB_STATE_AFTER:-}" != absent ] || exit 0
    echo '{"version":4,"terraform_version":"1.13.11","serial":2,"lineage":"abc-123","resources":[]}'
    exit 0 ;;
  *"show -json"*)
    if [ "\${STUB_STATE_AFTER:-}" = left ]; then
      echo '{"format_version":"1.0","values":{"root_module":{"resources":[{"mode":"managed","address":"aws_lb.this"}]}}}'
      exit 0
    fi
    echo '{"format_version":"1.0","values":{"root_module":{}}}'
    exit 0 ;;
esac
exit 0
SH
td_bastion="$tmpdir/td-bastion"
cat >"$td_bastion" <<SH
#!/usr/bin/env bash
echo "bastion \$*" >>"$td_log"
if [ "\${1:-}" = provision ] && [ -n "\${STUB_BLOCK_MARKER:-}" ]; then
  trap 'echo "bastion-interrupted" >>"$td_log"; exit 130' INT TERM
  touch "\$STUB_BLOCK_MARKER"
  while true; do sleep 0.2; done
fi
if [ "\${1:-}" = render ]; then
  out=""
  while [ \$# -gt 0 ]; do
    [ "\$1" = "--out" ] && { out="\$2"; shift 2; continue; }
    shift
  done
  if [ "\${STUB_SKIP_BACKEND_TF:-0}" != 1 ]; then
    mkdir -p "\$out/infrastructure/blueprints/aws-vm-fleet"
    : >"\$out/infrastructure/blueprints/aws-vm-fleet/backend.tf"
  else
    mkdir -p "\$out"
  fi
fi
if [ "\${1:-}" = destroy ] && [ -n "\${STUB_DESTROY_RC:-}" ]; then
  exit "\$STUB_DESTROY_RC"
fi
echo '{"status":"succeeded"}'
exit 0
SH
chmod +x "$stub_bin/aws" "$stub_bin/tofu" "$td_bastion"
cp "$work_dir/prepare.json" "$tmpdir/expected-match.json"
sed 's/qual-bucket-a/qual-bucket-orig/' "$work_dir/prepare.json" >"$tmpdir/expected-diff.json"

# Sol F4: provision must fail BEFORE invoking bastion plan/provision when state-backend lookup auth fails.
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=error QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
   QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
   QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   "$run" provision >"$out_err" 2>&1; then
  echo "FAIL: provision must fail when state-backend lookup auth fails" >&2
  fail=1
elif grep -q '^bastion ' "$td_log"; then
  echo "FAIL: provision called bastion despite failed state-backend auth check: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: provision: verifies state-backend lookup credentials before calling bastion"
fi

# Opus F1 / Sol F1: launch real `run.sh provision` blocked inside bastion, SIGKILL ONLY the outer
# wrapper PID (simulating runner root-shell death or wrapper kill), verify:
# 1) concurrent `provision` is STILL refused because the surviving child holds the inherited flock fd;
# 2) `teardown` sends SIGINT to the surviving child's process group, waits for it to exit cleanly,
#    acquires the lock, and runs destroy!
block_marker="$tmpdir/prov-blocked"
rm -f "$block_marker"
: >"$td_log"
PATH="$stub_bin:$PATH" STUB_AWS_STATE=present STUB_BLOCK_MARKER="$block_marker" \
  QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
  QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
  QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
  "$run" provision >"$tmpdir/prov-bg.out" 2>&1 &
outer_pid=$!
for _ in $(seq 1 80); do [ -f "$block_marker" ] && break; sleep 0.1; done
if [ ! -f "$block_marker" ]; then
  echo "FAIL: blocked provision stub did not start" >&2
  fail=1
else
  # Round-51 Sol F2: while the outer shell and wrapper are ALIVE, a recovery teardown missing its
  # prepare artifact AND a live-holder teardown must NOT signal the running provision worker!
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=1 \
     QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
     QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
     "$run" teardown >"$out_err" 2>&1; then
    echo "FAIL: recovery teardown without artifact must fail against live holder" >&2
    fail=1
  elif grep -q 'bastion-interrupted' "$td_log"; then
    echo "FAIL: unverified recovery teardown signaled live provision worker!" >&2
    fail=1
  else
    echo "ok: teardown: missing recovery artifact fails before signaling live provision worker"
  fi
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=1 QUAL_MODE=qualify \
     QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
     QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
     "$run" teardown >"$out_err" 2>&1; then
    echo "FAIL: teardown must not preempt a live non-orphaned provision worker" >&2
    fail=1
  elif grep -q 'bastion-interrupted' "$td_log"; then
    echo "FAIL: teardown signaled a live non-orphaned provision worker!" >&2
    fail=1
  else
    echo "ok: teardown: does not signal a live non-orphaned provision worker"
  fi

  wrapper_pid=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("wrapperPid",""))' "$work_dir/.qual.lock")
  kill -9 "$outer_pid" "$wrapper_pid" 2>/dev/null || true
  wait "$outer_pid" 2>/dev/null || true
  # Surviving bastion child MUST still hold the inherited flock fd, blocking concurrent provision!
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
     QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
     QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
     QUAL_WORK="$work_dir" QUAL_BASTION="$stub_bastion" \
     "$run" provision >"$out_err" 2>&1; then
    echo "FAIL: concurrent provision must stay blocked while surviving child holds inherited flock fd" >&2
    fail=1
  elif grep -q 'BASTION_SHOULD_NOT_RUN' "$out_err"; then
    echo "FAIL: concurrent provision invoked bastion while surviving child was alive" >&2
    fail=1
  else
    echo "ok: provision: inherited flock stays held after wrapper SIGKILL while child runs"
  fi
  # Teardown interrupts the surviving child's process group, waits for exit, acquires lock, and runs destroy!
  : >"$work_dir/provision-complete.ok"
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=10 QUAL_MODE=qualify \
     QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
     QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
     "$run" teardown >"$out_err" 2>&1; then
    if grep -q 'bastion-interrupted' "$td_log" && grep -q '^bastion destroy ' "$td_log"; then
      echo "ok: teardown: interrupts orphaned child group, acquires inherited flock, and runs destroy"
    else
      echo "FAIL: teardown did not interrupt child and run destroy: $(cat "$td_log")" >&2
      fail=1
    fi
  else
    echo "FAIL: teardown failed to recover from orphaned provision child: $(cat "$out_err")" >&2
    fail=1
  fi
fi

# Round-52 Sol F2: detached launcher exits normally while run.sh + wrapper remain alive;
# teardown must NOT treat an exited launcher as an orphaned worker.
rm -f "$block_marker"
: >"$td_log"
bash -c '
  PATH="'"$stub_bin"':$PATH" STUB_AWS_STATE=present STUB_BLOCK_MARKER="'"$block_marker"'" \
    QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
    QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
    QUAL_WORK="'"$work_dir"'" QUAL_BASTION="'"$td_bastion"'" \
    "'"$run"'" provision >"'"$tmpdir"'/prov-detached.out" 2>&1 </dev/null &
'
for _ in $(seq 1 80); do [ -f "$block_marker" ] && break; sleep 0.1; done
if [ ! -f "$block_marker" ]; then
  echo "FAIL: detached provision stub did not start" >&2
  fail=1
else
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=1 QUAL_MODE=qualify \
     QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
     QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
     "$run" teardown >"$out_err" 2>&1; then
    echo "FAIL: teardown must not interrupt a detached live provision whose launcher exited" >&2
    fail=1
  elif grep -q 'bastion-interrupted' "$td_log"; then
    echo "FAIL: teardown signaled live provision after its launcher exited!" >&2
    fail=1
  else
    echo "ok: teardown: does not signal live provision when only its launcher exited"
  fi
  # Also test late-orphaning grace period: stub ignores SIGINT (logs it) and exits on SIGTERM.
  # Kill wrapper late in a 3s wait with QUAL_TEARDOWN_TERM_GRACE=5 -> must send SIGINT, NOT SIGTERM!
  det_wrapper=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("wrapperPid",""))' "$work_dir/.qual.lock")
  det_caller=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("callerPid",""))' "$work_dir/.qual.lock")
  kill -TERM "$det_wrapper" 2>/dev/null || true
  for _ in $(seq 1 50); do kill -0 "$det_wrapper" 2>/dev/null || break; sleep 0.1; done
  kill -9 "$det_caller" "$det_wrapper" 2>/dev/null || true
fi

# Late-orphaning escalation grace test: SIGTERM must be measured from first SIGINT, not teardown start.
sig_log="$tmpdir/late-orphan-sigs.log"
late_bastion="$tmpdir/late-bastion"
cat >"$late_bastion" <<PY
#!/usr/bin/env python3
import signal, sys, time
if len(sys.argv) > 1 and sys.argv[1] == "provision":
    def on_int(_s, _f):
        with open("$sig_log", "a") as fh:
            fh.write("SIGINT\n")
    def on_term(_s, _f):
        with open("$sig_log", "a") as fh:
            fh.write("SIGTERM\n")
        sys.exit(143)
    signal.signal(signal.SIGINT, on_int)
    signal.signal(signal.SIGTERM, on_term)
    open("$block_marker", "w").close()
    while True:
        time.sleep(0.1)
print('{"status":"succeeded"}')
PY
chmod +x "$late_bastion"
rm -f "$block_marker" "$sig_log"
PATH="$stub_bin:$PATH" STUB_AWS_STATE=present \
  QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
  QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
  QUAL_WORK="$work_dir" QUAL_BASTION="$late_bastion" \
  "$run" provision >"$tmpdir/late-prov.out" 2>&1 &
late_outer=$!
for _ in $(seq 1 80); do [ -f "$block_marker" ] && break; sleep 0.1; done
if [ ! -f "$block_marker" ]; then
  echo "FAIL: late-orphan provision stub did not start" >&2
  fail=1
else
  late_wrapper=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("wrapperPid",""))' "$work_dir/.qual.lock")
  late_pgid=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pgid",""))' "$work_dir/.qual.lock")
  # Start teardown with wait=3s and grace=5s; kill wrapper after 2s so first SIGINT lands at t=2s.
  PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=3 QUAL_TEARDOWN_TERM_GRACE=5 \
    QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
    QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
    "$run" teardown >"$out_err" 2>&1 &
  td_pid=$!
  sleep 1.8
  kill -9 "$late_outer" "$late_wrapper" 2>/dev/null || true
  wait "$late_outer" 2>/dev/null || true
  wait "$td_pid" 2>/dev/null || true
  got_sigs=$(tr '\n' ',' <"$sig_log" 2>/dev/null || true)
  kill -9 -- "-$late_pgid" 2>/dev/null || true
  sleep 0.2
  if [ "$got_sigs" = "SIGINT," ]; then
    echo "ok: teardown: measures SIGTERM escalation grace from first SIGINT, not teardown start"
  else
    echo "FAIL: late-orphaned worker expected only SIGINT before grace elapsed, got: '$got_sigs'" >&2
    fail=1
  fi
fi

# Round-53 Sol F5: when wait budget extends beyond term_grace, teardown sends SIGINT, waits the full
# grace window, then escalates to SIGTERM, acquires the lock, and runs destroy.
rm -f "$block_marker" "$sig_log"
: >"$td_log"
PATH="$stub_bin:$PATH" STUB_AWS_STATE=present \
  QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
  QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
  QUAL_WORK="$work_dir" QUAL_BASTION="$late_bastion" \
  "$run" provision >"$tmpdir/esc-prov.out" 2>&1 &
esc_outer=$!
for _ in $(seq 1 80); do [ -f "$block_marker" ] && break; sleep 0.1; done
if [ ! -f "$block_marker" ]; then
  echo "FAIL: escalation provision stub did not start" >&2
  fail=1
else
  esc_wrapper=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("wrapperPid",""))' "$work_dir/.qual.lock")
  kill -9 "$esc_outer" "$esc_wrapper" 2>/dev/null || true
  wait "$esc_outer" 2>/dev/null || true
  : >"$work_dir/provision-complete.ok"
  t0=$(python3 -I -c 'import time; print(time.monotonic())')
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=6 QUAL_TEARDOWN_TERM_GRACE=1.5 \
     QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
     QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
     "$run" teardown >"$out_err" 2>&1; then
    t1=$(python3 -I -c 'import time; print(time.monotonic())')
    elapsed_ok=$(python3 -I -c 'import sys; print("yes" if (float(sys.argv[2]) - float(sys.argv[1])) >= 1.3 else "no")' "$t0" "$t1")
    got_sigs=$(tr '\n' ',' <"$sig_log" 2>/dev/null || true)
    if [ "$got_sigs" = "SIGINT,SIGTERM," ] && [ "$elapsed_ok" = "yes" ] && grep -q '^bastion destroy ' "$td_log"; then
      echo "ok: teardown: escalates to SIGTERM only after full grace window and completes destroy"
    else
      echo "FAIL: escalation test unexpected result: sigs='$got_sigs' elapsed_ok='$elapsed_ok' log=$(cat "$td_log")" >&2
      fail=1
    fi
  else
    echo "FAIL: teardown escalation failed: $(cat "$out_err")" >&2
    fail=1
  fi
fi

# Round-54 Sol F7: two concurrent teardown contenders against the same orphaned worker must
# coordinate via .qual.lock.signal.state so the worker receives AT MOST ONE SIGINT during the grace window.
rm -f "$block_marker" "$sig_log"
PATH="$stub_bin:$PATH" STUB_AWS_STATE=present \
  QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
  QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
  QUAL_WORK="$work_dir" QUAL_BASTION="$late_bastion" \
  "$run" provision >"$tmpdir/conc-prov.out" 2>&1 &
conc_outer=$!
for _ in $(seq 1 80); do [ -f "$block_marker" ] && break; sleep 0.1; done
if [ ! -f "$block_marker" ]; then
  echo "FAIL: concurrent-recovery provision stub did not start" >&2
  fail=1
else
  conc_wrapper=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("wrapperPid",""))' "$work_dir/.qual.lock")
  conc_pgid=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pgid",""))' "$work_dir/.qual.lock")
  kill -9 "$conc_outer" "$conc_wrapper" 2>/dev/null || true
  wait "$conc_outer" 2>/dev/null || true
  PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=2 QUAL_TEARDOWN_TERM_GRACE=10 \
    QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
    QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
    "$run" teardown >"$tmpdir/conc-td1.out" 2>&1 &
  td1_pid=$!
  sleep 0.3
  PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=2 QUAL_TEARDOWN_TERM_GRACE=10 \
    QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
    QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
    "$run" teardown >"$tmpdir/conc-td2.out" 2>&1 &
  td2_pid=$!
  wait "$td1_pid" 2>/dev/null || true
  wait "$td2_pid" 2>/dev/null || true
  got_sigs=$(tr '\n' ',' <"$sig_log" 2>/dev/null || true)
  kill -9 -- "-$conc_pgid" 2>/dev/null || true
  sleep 0.2
  if [ "$got_sigs" = "SIGINT," ]; then
    echo "ok: teardown: concurrent recovery contenders deliver at most one SIGINT during grace window"
  else
    echo "FAIL: concurrent recovery contenders sent unexpected signals: '$got_sigs'" >&2
    fail=1
  fi
fi

# Round-55/56 Sol F8/F7: outer run.sh PID execs into Python supervisor (fwd_outer == wrapperPid),
# so SIGINT sent to the launched run.sh PID enters coordinate_signal() directly (recording
# firstIntAt in the shared monotonic ledger); after SIGKILL of outer PID during grace, recovery
# teardown must NOT send a second SIGINT.
rm -f "$block_marker" "$sig_log"
PATH="$stub_bin:$PATH" STUB_AWS_STATE=present \
  QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
  QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
  QUAL_WORK="$work_dir" QUAL_BASTION="$late_bastion" \
  "$run" provision >"$tmpdir/fwd-prov.out" 2>&1 &
fwd_outer=$!
for _ in $(seq 1 80); do [ -f "$block_marker" ] && break; sleep 0.1; done
if [ ! -f "$block_marker" ]; then
  echo "FAIL: supervised-cancel provision stub did not start" >&2
  fail=1
else
  fwd_wrapper=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("wrapperPid",""))' "$work_dir/.qual.lock")
  fwd_pgid=$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("pgid",""))' "$work_dir/.qual.lock")
  kill -INT "$fwd_outer" 2>/dev/null || true
  for _ in $(seq 1 30); do [ -s "$sig_log" ] && break; sleep 0.1; done
  kill -9 "$fwd_outer" 2>/dev/null || true
  wait "$fwd_outer" 2>/dev/null || true
  PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_TEARDOWN_LOCK_WAIT=2 QUAL_TEARDOWN_TERM_GRACE=10 \
    QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
    QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
    "$run" teardown >"$out_err" 2>&1 || true
  got_sigs=$(tr '\n' ',' <"$sig_log" 2>/dev/null || true)
  kill -9 -- "-$fwd_pgid" 2>/dev/null || true
  sleep 0.2
  if [ "$fwd_outer" = "$fwd_wrapper" ] && [ "$got_sigs" = "SIGINT," ]; then
    echo "ok: teardown: outer run.sh PID shares monotonic signal ledger with recovery"
  else
    echo "FAIL: outer-PID supervised cancel + orphan recovery failed: outer='$fwd_outer' wrapper='$fwd_wrapper' sigs='$got_sigs'" >&2
    fail=1
  fi
fi

# Sol F2: omitted QUAL_MODE defaults to recovery (requiring QUAL_EXPECTED_PREPARE_JSON), and
# misspelled QUAL_MODE is rejected immediately — even when remote state exists.
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: teardown with omitted QUAL_MODE must default to recovery and require QUAL_EXPECTED_PREPARE_JSON" >&2
  fail=1
elif [ -s "$td_log" ]; then
  echo "FAIL: teardown with omitted QUAL_MODE invoked external tools: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: teardown: omitted QUAL_MODE defaults to recovery and requires QUAL_EXPECTED_PREPARE_JSON"
fi

: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=qulify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: teardown must reject misspelled QUAL_MODE" >&2
  fail=1
elif [ -s "$td_log" ]; then
  echo "FAIL: teardown with misspelled QUAL_MODE invoked external tools: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: teardown: rejects misspelled QUAL_MODE before calling external tools"
fi

# 1) mode=teardown without QUAL_EXPECTED_PREPARE_JSON must fail closed before touching aws/bastion/tofu.
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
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
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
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

# 4) Sol F3: recovery teardown (mode=teardown) destroys tracked state, verifies state-empty, and
#    still reports UNVERIFIED for pre-state resources with deterministic console names.
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   QUAL_EXPECTED_PREPARE_JSON="$tmpdir/expected-match.json" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: recovery teardown must report UNVERIFIED for pre-state resources" >&2
  fail=1
elif grep -q '^bastion destroy ' "$td_log" && grep -q 'bq-12345-qual-edge' "$out_err"; then
  echo "ok: teardown: recovery destroys tracked state and reports UNVERIFIED with deterministic names"
else
  echo "FAIL: recovery teardown unexpected output: $(cat "$out_err") / $(cat "$td_log")" >&2
  fail=1
fi

# Every message that sends the operator to the cloud console names both searches: the label and the
# generated names. Some resources take no labels, so the label alone misses them.
second='and, in a second search because some have no labels, with these names'
where="label bastion-qualification=bq-12345 $second (GCP address bq-12345-qual-edge and bq-12345-qual-*, Azure resource group bq-12345, AWS bq-12345-qual, bq-12345-qual-*)"
label=bq-12345
label_dir="$work_dir"
label_expected="$tmpdir/expected-match.json"
recovery_message() { # name expected-text aws-state state-after destroy-rc
  if PATH="$stub_bin:$PATH" STUB_AWS_STATE="$3" STUB_STATE_AFTER="$4" STUB_DESTROY_RC="$5" \
     QUAL_MODE=teardown QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 \
     QUAL_RUN_LABEL="$label" QUAL_WORK="$label_dir" QUAL_BASTION="$td_bastion" \
     QUAL_EXPECTED_PREPARE_JSON="$label_expected" \
     "$run" teardown >"$out_err" 2>&1; then
    echo "FAIL: teardown must fail: $1" >&2
    fail=1
  elif grep -F "$2" "$out_err" | grep -qF "$where"; then
    echo "ok: teardown: names the label and the generated names: $1"
  else
    echo "FAIL: teardown message lacks the label or the generated names ($1): $(cat "$out_err")" >&2
    fail=1
  fi
}
recovery_message "state absent before destroy" "before destroy; confirm" absent "" ""
recovery_message "resources left after destroy" "managed resources remain in state" present left ""
recovery_message "state absent after destroy" "no remote state object exists" present absent ""
recovery_message "destroy failed" "destroy exited 7" present "" 7
recovery_message "provision completion unknown" "UNVERIFIED for pre-state resources" present "" ""
# A label as long as an 11-digit run ID makes it: AWS load balancers and others get a shorter name.
label=bq-12345678901
label_dir="$tmpdir/long-label"
label_expected="$label_dir/prepare.json"
mkdir -p "$label_dir"
cp "$work_dir/ferrum-stack.yaml" "$work_dir/ferrum-stack.lock" "$label_dir/"
sed "s/bq-12345/$label/" "$work_dir/prepare.json" >"$label_expected"
where="label bastion-qualification=$label $second (GCP address $label-qual-edge and $label-qual-*, Azure resource group $label, AWS $label-qual, $label-qual-* and bq-12345678-fe0446-*)"
recovery_message "long run label" "before destroy; confirm" absent "" ""

# 5) Sol F3: interrupted/failed provision (QUAL_MODE=qualify without provision-complete.ok) destroys
#    tracked state and reports UNVERIFIED; completed provision (with provision-complete.ok) exits 0.
rm -f "$work_dir/provision-complete.ok"
: >"$work_dir/plan.json"
: >"$td_log"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: qualify teardown after incomplete provision must report UNVERIFIED" >&2
  fail=1
elif grep -q '^bastion destroy ' "$td_log" && grep -q 'UNVERIFIED for pre-state resources' "$out_err"; then
  echo "ok: teardown: incomplete provision destroys tracked state and reports UNVERIFIED"
else
  echo "FAIL: incomplete provision teardown unexpected output: $(cat "$out_err")" >&2
  fail=1
fi

: >"$work_dir/provision-complete.ok"
: >"$td_log"
# Round-51 Sol F4: inherited TF_WORKSPACE/TF_DATA_DIR/TF_CLI_ARGS* must be stripped/pinned to default on tofu audit calls!
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   TF_WORKSPACE=staging TF_DATA_DIR=/tmp/bad-tf-dir TF_CLI_ARGS=-no-color TF_CLI_ARGS_init=-reconfigure \
   "$run" teardown >"$out_err" 2>&1; then
  echo "ok: teardown: completed provision + verified empty state exits 0 with sanitized TF_* env"
else
  echo "FAIL: teardown after completed provision should succeed: $(cat "$out_err")" >&2
  fail=1
fi

# Round-52 Opus F2 / Sol F5: tofu_clean must succeed with NO TF_* variables set, including under /bin/bash (Bash 3.2 on macOS).
: >"$td_log"
if env -u TF_WORKSPACE -u TF_DATA_DIR -u TF_CLI_ARGS \
   PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=qualify QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 \
   QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   /bin/bash "$run" teardown >"$out_err" 2>&1; then
  echo "ok: teardown: tofu_clean works with no TF_* overrides under /bin/bash"
else
  echo "FAIL: teardown under /bin/bash with no TF_* vars failed: $(cat "$out_err")" >&2
  fail=1
fi

# Round-52 Sol F4: relative QUAL_WORK must resolve to an absolute path and never fall back to '.' when backend.tf is absent.
rel_parent="$tmpdir/rel-caller"
mkdir -p "$rel_parent"
rel_parent_real=$(cd "$rel_parent" && pwd -P)
: >"$rel_parent/backend.tf"
cp -R "$work_dir" "$rel_parent/rel-work"
: >"$rel_parent/rel-work/provision-complete.ok"
: >"$td_log"
if (cd "$rel_parent" && PATH="$stub_bin:$PATH" STUB_AWS_STATE=present QUAL_MODE=qualify QUAL_PROVIDER=aws \
   QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="./rel-work" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1); then
  if grep -q "tofu -chdir=$rel_parent_real/rel-work/state-check/infrastructure/blueprints/aws-vm-fleet init" "$td_log"; then
    echo "ok: teardown: relative QUAL_WORK resolves to absolute path for render and tofu audit"
  else
    echo "FAIL: relative QUAL_WORK ran tofu in wrong directory: $(cat "$td_log")" >&2
    fail=1
  fi
else
  echo "FAIL: teardown with relative QUAL_WORK failed: $(cat "$out_err")" >&2
  fail=1
fi
: >"$td_log"
if (cd "$rel_parent" && PATH="$stub_bin:$PATH" STUB_AWS_STATE=present STUB_SKIP_BACKEND_TF=1 QUAL_MODE=qualify QUAL_PROVIDER=aws \
   QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="./rel-work" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1); then
  echo "FAIL: teardown must fail when rendered backend.tf is absent instead of auditing '.'" >&2
  fail=1
elif grep -q '^tofu ' "$td_log"; then
  echo "FAIL: teardown invoked tofu when rendered backend.tf was absent: $(cat "$td_log")" >&2
  fail=1
else
  echo "ok: teardown: missing rendered backend.tf fails without auditing caller cwd"
fi

# Round-55 Sol F9: when tofu show fails after tofu state pull succeeds, raw state files must NEVER
# be left inside $WORK where workflow evidence upload could capture them.
cat >"$stub_bin/tofu" <<SH
#!/usr/bin/env bash
echo "tofu \$* [WS=\${TF_WORKSPACE:-} DATA=\${TF_DATA_DIR:-} CLI=\${TF_CLI_ARGS:-}\${TF_CLI_ARGS_init:-}]" >>"$td_log"
if [ "\${TF_WORKSPACE:-}" != "default" ] || [ -n "\${TF_DATA_DIR:-}" ] || [ -n "\${TF_CLI_ARGS:-}" ] || [ -n "\${TF_CLI_ARGS_init:-}" ]; then
  echo "FAIL: unsanitized TF_* env reached tofu" >&2
  exit 98
fi
if printf '%s\n' "\$@" | grep -q '^pull$'; then
  echo '{"version":4,"lineage":"abc","serial":2,"resources":[{"type":"aws_instance"}]}'
  exit 0
fi
if printf '%s\n' "\$@" | grep -q '^show$'; then
  if [ "\${STUB_TOFU_SHOW_SLEEP:-0}" = 1 ]; then
    : >"\${STUB_TOFU_SHOW_MARKER}"
    sleep 30
    exit 0
  fi
  if [ "\${STUB_TOFU_SHOW_FAIL:-0}" = 1 ]; then
    echo "simulated tofu show error" >&2
    exit 1
  fi
  echo '{"values":{"root_module":{"resources":[]}}}'
  exit 0
fi
exit 0
SH
chmod +x "$stub_bin/tofu"
if PATH="$stub_bin:$PATH" STUB_AWS_STATE=present STUB_TOFU_SHOW_FAIL=1 QUAL_MODE=qualify QUAL_PROVIDER=aws \
   QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
   "$run" teardown >"$out_err" 2>&1; then
  echo "FAIL: teardown should fail when tofu show fails" >&2
  fail=1
elif [ -e "$work_dir/state-pull.json" ] || [ -e "$work_dir/state-after-destroy.json" ]; then
  echo "FAIL: raw OpenTofu state JSON was written into \$WORK!" >&2
  fail=1
else
  echo "ok: teardown: failed audit never leaves raw state JSON in work directory"
fi
# Round-56 Sol F8: SIGTERM cancellation while tofu show is running must remove the private temp dir.
audit_tmp="$tmpdir/audit-tmp"
show_marker="$tmpdir/tofu-show-started"
mkdir -p "$audit_tmp"
rm -f "$show_marker"
# Deleting the directory takes a second here, so teardown must wait for it before it returns.
cat >"$stub_bin/rm" <<'SH'
#!/bin/sh
case "$*" in *bastion-qual-state.*) sleep 1 ;; esac
exec /bin/rm "$@"
SH
chmod +x "$stub_bin/rm"
TMPDIR="$audit_tmp" PATH="$stub_bin:$PATH" STUB_AWS_STATE=present STUB_TOFU_SHOW_SLEEP=1 \
  STUB_TOFU_SHOW_MARKER="$show_marker" QUAL_MODE=qualify QUAL_PROVIDER=aws \
  QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 QUAL_WORK="$work_dir" QUAL_BASTION="$td_bastion" \
  "$run" teardown >"$out_err" 2>&1 &
cancel_td=$!
for _ in $(seq 1 80); do [ -f "$show_marker" ] && break; sleep 0.1; done
if [ ! -f "$show_marker" ]; then
  kill -9 "$cancel_td" 2>/dev/null || true
  echo "FAIL: tofu show sleep stub did not start" >&2
  fail=1
else
  kill -TERM "$cancel_td" 2>/dev/null || true
  wait "$cancel_td" 2>/dev/null || true
  leftover=$(find "$audit_tmp" -maxdepth 1 -name 'bastion-qual-state.*' 2>/dev/null || true)
  if [ -z "$leftover" ]; then
    echo "ok: teardown: canceling audit via SIGTERM cleans private raw-state temp directory"
  else
    echo "FAIL: private raw-state temp directory leaked after SIGTERM: $leftover" >&2
    fail=1
  fi
fi
rm -f "$stub_bin/rm"

# Round-51/52 Sol F3: backend-native credential precedence:
#   GCS: GOOGLE_OAUTH_ACCESS_TOKEN -> GOOGLE_BACKEND_CREDENTIALS -> GOOGLE_CREDENTIALS -> ADC -> gcloud
#        (honoring GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT)
#   Azure: ARM_OIDC_TOKEN -> ARM_OIDC_TOKEN_FILE_PATH -> AZURE_FEDERATED_TOKEN_FILE -> ARM_OIDC_TOKEN_FILE -> GitHub OIDC -> az
gcp_prep="$tmpdir/gcp-prepare.json"
cat >"$gcp_prep" <<'JSON'
{
  "backend": {
    "config": {"bucket": "gcp-state-bucket", "prefix": "bastion-qualification/bq-12345"},
    "type": "gcs"
  }
}
JSON
gcp_cred_file="$tmpdir/backend-sa.json"
echo '{"type":"service_account"}' >"$gcp_cred_file"
gcloud_log="$tmpdir/gcloud.log"
cat >"$stub_bin/gcloud" <<SH
#!/usr/bin/env bash
echo "gcloud \$* [GAC=\${GOOGLE_APPLICATION_CREDENTIALS:-} OVERRIDE=\${CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE:-}]" >>"$gcloud_log"
if [ "\$1 \$2 \$3" = "auth application-default print-access-token" ]; then
  # Force fallback to storage objects describe so we verify credential env without live HTTP.
  exit 1
fi
if [ -n "\${STUB_GCP_REQUIRE_IMPERSONATE:-}" ]; then
  if printf '%s\n' "\$@" | grep -Fxq -- "--impersonate-service-account=\${STUB_GCP_REQUIRE_IMPERSONATE}"; then
    echo "bastion-qualification/bq-12345/default.tfstate"
    exit 0
  fi
  echo "ERROR: 403 base identity lacks bucket permission (must impersonate \${STUB_GCP_REQUIRE_IMPERSONATE})" >&2
  exit 1
fi
if [ "\${GOOGLE_APPLICATION_CREDENTIALS:-}" = "$gcp_cred_file" ] && [ "\${CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE:-}" = "$gcp_cred_file" ]; then
  echo "bastion-qualification/bq-12345/default.tfstate"
  exit 0
fi
echo "ERROR: ambient account lacks bucket permission" >&2
exit 1
SH
chmod +x "$stub_bin/gcloud"
: >"$gcloud_log"
got_gcs=$(PATH="$stub_bin:$PATH" GOOGLE_BACKEND_CREDENTIALS="$gcp_cred_file" GOOGLE_APPLICATION_CREDENTIALS=/nonexistent/ambient.json \
  "$run" remote-state-exists "$gcp_prep" 2>"$out_err" || true)
expect "remote-state-exists: GOOGLE_BACKEND_CREDENTIALS takes precedence over ambient ADC" "present" "$got_gcs"

# Round-52 Sol F3: GOOGLE_OAUTH_ACCESS_TOKEN takes precedence over GOOGLE_BACKEND_CREDENTIALS (OpenTofu 1.13.11 order),
# and GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT triggers IAM impersonation (or --impersonate-service-account on gcloud).
: >"$gcloud_log"
if PATH="$stub_bin:$PATH" HTTPS_PROXY="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
   GOOGLE_OAUTH_ACCESS_TOKEN="fresh-token" GOOGLE_BACKEND_CREDENTIALS="/nonexistent/stale.json" \
   "$run" remote-state-exists "$gcp_prep" >"$out_err" 2>&1; then
  echo "FAIL: token lookup with closed loopback proxy should not succeed" >&2
  fail=1
elif [ -s "$gcloud_log" ] || grep -q 'GOOGLE_BACKEND_CREDENTIALS' "$out_err" || ! grep -q 'GCS object lookup failed' "$out_err"; then
  echo "FAIL: GOOGLE_OAUTH_ACCESS_TOKEN did not take precedence over GOOGLE_BACKEND_CREDENTIALS: $(cat "$out_err")" >&2
  fail=1
else
  echo "ok: remote-state-exists: GOOGLE_OAUTH_ACCESS_TOKEN takes precedence over GOOGLE_BACKEND_CREDENTIALS"
fi
if PATH="$stub_bin:$PATH" HTTPS_PROXY="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
   GOOGLE_OAUTH_ACCESS_TOKEN="fresh-token" GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT="tf-state@proj.iam.gserviceaccount.com" \
   "$run" remote-state-exists "$gcp_prep" >"$out_err" 2>&1; then
  echo "FAIL: impersonated token lookup with closed loopback proxy should not succeed" >&2
  fail=1
elif ! grep -q 'IAM impersonation for tf-state@proj.iam.gserviceaccount.com failed' "$out_err"; then
  echo "FAIL: GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT was not applied on token lookup: $(cat "$out_err")" >&2
  fail=1
else
  echo "ok: remote-state-exists: applies GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT on token lookup"
fi
: >"$gcloud_log"
got_gcs_imp=$(PATH="$stub_bin:$PATH" GOOGLE_BACKEND_CREDENTIALS="$gcp_cred_file" \
  GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT="tf-state@proj.iam.gserviceaccount.com" \
  "$run" remote-state-exists "$gcp_prep" 2>"$out_err" || true)
if [ "$got_gcs_imp" = "present" ] && grep -q -- '--impersonate-service-account=tf-state@proj.iam.gserviceaccount.com' "$gcloud_log"; then
  echo "ok: remote-state-exists: passes --impersonate-service-account to gcloud fallback"
else
  echo "FAIL: gcloud fallback did not pass --impersonate-service-account: got='$got_gcs_imp' log=$(cat "$gcloud_log") err=$(cat "$out_err")" >&2
  fail=1
fi
# Round-53 Sol F6: GOOGLE_IMPERSONATE_SERVICE_ACCOUNT fallback (matching OpenTofu 1.13.11) when
# only the impersonated principal can read the bucket (base identity gets 403).
: >"$gcloud_log"
if PATH="$stub_bin:$PATH" STUB_GCP_REQUIRE_IMPERSONATE="tf-state@proj.iam.gserviceaccount.com" \
   GOOGLE_BACKEND_CREDENTIALS="$gcp_cred_file" \
   "$run" remote-state-exists "$gcp_prep" >"$out_err" 2>&1; then
  echo "FAIL: un-impersonated base identity should fail with 403 in stub" >&2
  fail=1
else
  got_gcs_fb=$(PATH="$stub_bin:$PATH" STUB_GCP_REQUIRE_IMPERSONATE="tf-state@proj.iam.gserviceaccount.com" \
    GOOGLE_BACKEND_CREDENTIALS="$gcp_cred_file" \
    GOOGLE_IMPERSONATE_SERVICE_ACCOUNT="tf-state@proj.iam.gserviceaccount.com" \
    "$run" remote-state-exists "$gcp_prep" 2>"$out_err" || true)
  expect "remote-state-exists: honors GOOGLE_IMPERSONATE_SERVICE_ACCOUNT fallback when base identity gets 403" "present" "$got_gcs_fb"
fi
if PATH="$stub_bin:$PATH" HTTPS_PROXY="http://127.0.0.1:1" https_proxy="http://127.0.0.1:1" \
   GOOGLE_OAUTH_ACCESS_TOKEN="fresh-token" GOOGLE_IMPERSONATE_SERVICE_ACCOUNT="tf-state-fb@proj.iam.gserviceaccount.com" \
   "$run" remote-state-exists "$gcp_prep" >"$out_err" 2>&1; then
  echo "FAIL: impersonated token fallback with closed loopback proxy should not succeed" >&2
  fail=1
elif ! grep -q 'IAM impersonation for tf-state-fb@proj.iam.gserviceaccount.com failed' "$out_err"; then
  echo "FAIL: GOOGLE_IMPERSONATE_SERVICE_ACCOUNT fallback was not applied on token lookup: $(cat "$out_err")" >&2
  fail=1
else
  echo "ok: remote-state-exists: applies GOOGLE_IMPERSONATE_SERVICE_ACCOUNT fallback on token lookup"
fi

# Round-54 Sol F8: prepare -> prepare.json preserves GCS impersonate_service_account_delegates list
# and feeds it through to remote-state-exists.
gcp_work="$tmpdir/gcp-prep-work"
gcp_prep_bastion="$tmpdir/gcp-prep-bastion"
cat >"$gcp_prep_bastion" <<'SH'
#!/usr/bin/env bash
if [ "${1:-}" = lock ]; then
  echo 'version: 1' > ferrum-stack.lock
fi
exit 0
SH
chmod +x "$gcp_prep_bastion"
if PATH="$stub_bin:$PATH" QUAL_PROVIDER=gcp QUAL_REGION=europe-west1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-99999 \
   QUAL_AUTHORIZATION="I authorize billable gcp resources in europe-west1 for 60 minutes" \
   QUAL_STATE_BUCKET=gcp-state-bucket QUAL_PROJECT_ID=demo-proj QUAL_CLIENT_CIDR=203.0.113.10/32 \
   QUAL_GCS_IMPERSONATE_SERVICE_ACCOUNT="tf-state@proj.iam.gserviceaccount.com" \
   QUAL_GCS_IMPERSONATE_DELEGATES="hop1@proj.iam.gserviceaccount.com,hop2@proj.iam.gserviceaccount.com" \
   QUAL_WORK="$gcp_work" QUAL_BASTION="$gcp_prep_bastion" \
   "$run" prepare >"$out_err" 2>&1; then
  if python3 -I - "$gcp_work/prepare.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
cfg = d["backend"]["config"]
assert cfg["impersonate_service_account"] == "tf-state@proj.iam.gserviceaccount.com", cfg
assert cfg["impersonate_service_account_delegates"] == [
    "hop1@proj.iam.gserviceaccount.com",
    "hop2@proj.iam.gserviceaccount.com",
], cfg
PY
  then
    if PATH="$stub_bin:$PATH" GOOGLE_BACKEND_CREDENTIALS="$gcp_cred_file" \
       "$run" remote-state-exists "$gcp_work/prepare.json" >"$out_err" 2>&1; then
      echo "FAIL: delegates in prepare.json should require ADC token exchange instead of silently dropping delegates on gcloud fallback" >&2
      fail=1
    elif grep -q 'impersonate_service_account_delegates is configured' "$out_err"; then
      echo "ok: prepare -> remote-state-exists: preserves and consumes GCS impersonate_service_account_delegates list"
    else
      echo "FAIL: unexpected delegates lookup error: $(cat "$out_err")" >&2
      fail=1
    fi
  else
    echo "FAIL: prepare.json did not preserve impersonate_service_account_delegates list" >&2
    fail=1
  fi
else
  echo "FAIL: gcp prepare with delegates failed: $(cat "$out_err")" >&2
  fail=1
fi

az_prep="$tmpdir/az-prepare.json"
cat >"$az_prep" <<'JSON'
{
  "backend": {
    "config": {"storage_account_name": "qualacct", "container_name": "tfstate", "key": "bastion-qualification/bq-12345.tfstate"},
    "type": "azurerm"
  }
}
JSON
cat >"$stub_bin/az" <<'SH'
#!/usr/bin/env bash
echo "AZ_SHOULD_NOT_RUN" >&2
exit 99
SH
chmod +x "$stub_bin/az"
if PATH="$stub_bin:$PATH" ARM_CLIENT_ID=cid ARM_TENANT_ID=tid ARM_OIDC_TOKEN_FILE_PATH="$tmpdir/missing-oidc-token" \
   "$run" remote-state-exists "$az_prep" >"$out_err" 2>&1; then
  echo "FAIL: unreadable ARM_OIDC_TOKEN_FILE_PATH must fail instead of falling through to az" >&2
  fail=1
elif grep -q 'AZ_SHOULD_NOT_RUN' "$out_err" || ! grep -q 'ARM_OIDC_TOKEN_FILE_PATH' "$out_err"; then
  echo "FAIL: ARM_OIDC_TOKEN_FILE_PATH was not checked before az CLI: $(cat "$out_err")" >&2
  fail=1
else
  echo "ok: remote-state-exists: honors ARM_OIDC_TOKEN_FILE_PATH before az CLI"
fi
if PATH="$stub_bin:$PATH" ARM_CLIENT_ID=cid ARM_TENANT_ID=tid AZURE_FEDERATED_TOKEN_FILE="$tmpdir/missing-fed-token" \
   "$run" remote-state-exists "$az_prep" >"$out_err" 2>&1; then
  echo "FAIL: unreadable AZURE_FEDERATED_TOKEN_FILE must fail instead of falling through to az" >&2
  fail=1
elif grep -q 'AZ_SHOULD_NOT_RUN' "$out_err" || ! grep -q 'AZURE_FEDERATED_TOKEN_FILE' "$out_err"; then
  echo "FAIL: AZURE_FEDERATED_TOKEN_FILE was not checked before az CLI: $(cat "$out_err")" >&2
  fail=1
else
  echo "ok: remote-state-exists: honors AZURE_FEDERATED_TOKEN_FILE before az CLI"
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
