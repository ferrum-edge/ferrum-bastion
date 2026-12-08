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
# Round-48 Sol F3: an active `.qual.lock` must serialize overlapping operations on the same $WORK.
mkdir -p "$work_dir/.qual.lock"
echo "99999" >"$work_dir/.qual.lock/pid"
if QUAL_PROVIDER=aws QUAL_REGION=eu-west-1 QUAL_TTL_MINUTES=60 QUAL_RUN_LABEL=bq-12345 \
   QUAL_AUTHORIZATION="I authorize billable aws resources in eu-west-1 for 60 minutes" \
   QUAL_WORK="$work_dir" QUAL_BASTION="$stub_bastion" \
   "$run" provision >"$out_err" 2>&1; then
  echo "FAIL: provision must fail when $work_dir/.qual.lock is held" >&2
  fail=1
elif grep -q 'BASTION_SHOULD_NOT_RUN' "$out_err"; then
  echo "FAIL: provision invoked bastion despite active .qual.lock" >&2
  fail=1
else
  echo "ok: provision: refuses overlapping operation when .qual.lock is held"
fi
rm -rf "$work_dir/.qual.lock"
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
