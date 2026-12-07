#!/usr/bin/env bash
# Ferrum Bastion: post-deployment gateway acceptance with the Ferrum Anvil CLI.
#
# Usage (the ferrum-bastion CLI calls exactly this):
#   integrations/anvil/run-acceptance.sh --base-url <url> --report-dir <dir>
#       [--load --i-am-authorized --vus N --duration S --max-rps R]
#
#   --base-url URL      Ferrum Edge PROXY listener, http(s)://host[:port][/prefix] (no credentials,
#                       query or fragment). A trailing slash is removed.
#   --report-dir DIR    Created if missing. Receives JUnit, JSON and HTML reports, run-acceptance.log
#                       and summary.json (file names in README.md).
#   --load              Also run a bounded load test after acceptance passed. Needs --i-am-authorized,
#                       --vus, --duration and --max-rps, and a suite that names real routes
#                       (BASTION_ANVIL_OPENAPI): the bundled suite only probes an unrouted path.
#   --i-am-authorized   You own the destination or are authorized to load-test it (passed to
#                       `anvil load run --i-am-authorized`).
#   --vus N             1..500   concurrent iterations (`anvil load create --max-in-flight N`).
#   --duration S        1..3600  seconds the rate is held (`anvil load create --duration S`).
#   --max-rps R         1..10000 requests per second. Enforced as an open arrival rate:
#                       `anvil load create --rate floor(R / requests-per-iteration)`.
#
# Optional environment (never changes the flag contract):
#   ANVIL_BIN                 path of the `anvil` binary (default: `anvil` on PATH).
#   BASTION_ANVIL_OPENAPI     OpenAPI/Swagger document that REPLACES the bundled proxy suite, e.g. one
#                             listing migrated routes. Use document-level `servers` only (or none): the
#                             script sets the imported `baseUrl` variable to --base-url, and path- or
#                             operation-level servers override it (anvil docs/import.md:836-837).
#                             Give every parameter an example; header parameters (e.g. Host) are sent.
#   BASTION_ANVIL_FAIL_ON     comma list of transport,application,assertions for the proxy suite.
#                             Default: `transport` for the bundled suite, Anvil's default (all three)
#                             for BASTION_ANVIL_OPENAPI.
#   BASTION_ANVIL_ADMIN_URL   Edge ADMIN listener (e.g. http://127.0.0.1:9000). When set, /live and
#                             /health are checked too (suites/edge-admin-health.openapi.yaml).
#   BASTION_ANVIL_CA_FILE     PEM CA bundle to trust instead of the system store (exported to anvil as
#                             SSL_CERT_FILE; behaviour of rustls-native-certs 0.8.5, which Anvil 1.0.0
#                             uses: crates/anvil-transport/src/tls.rs:84-90). For evaluation gateways
#                             with a private or self-signed CA.
#
# Exit codes: 0 every check passed · 1 transport/application failure (anvil) · 2 assertion failure
# (anvil) · 3 usage error or a run that could not start (anvil or this script) · 6 `anvil` is not
# installed. With several anvil runs the most severe code wins (3 > 2 > 1 > 0); an anvil exit code
# outside 0-3 (for example 101 after a panic) is reported as 1 and recorded in summary.json.
#
# Isolation: every run uses a fresh ANVIL_DATA_DIR (mktemp, mode 0700, deleted on exit) holding a
# throwaway profile whose random passphrase is passed only on stdin (`--passphrase-stdin`,
# anvil crates/anvil-cli/src/main.rs:64-66,584-591), never in argv or ANVIL_PASSPHRASE. Nothing is
# written to the operator's own Anvil profiles.
set -euo pipefail

readonly EXIT_USAGE=3
readonly EXIT_NO_ANVIL=6
# Bastion's own caps (stricter than Anvil's: 5,000 VUs / 100,000 per second / 24 h, docs/load.md:662-668).
readonly MAX_VUS=500
readonly MAX_DURATION=3600
readonly MAX_RPS=10000
# Anvil chains at most 64 requests per iteration (docs/load.md, Bounds).
readonly MAX_CHAIN=64
# Abort a load run when more than this percentage of units fail over a 10 s window
# (`anvil load create --abort-failure-pct`, crates/anvil-cli/src/specs_load.rs:247-249,374).
readonly ABORT_FAILURE_PCT=25
readonly PINNED_ANVIL_VERSION="1.0.0"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly script_dir
readonly bundled_suite="$script_dir/suites/edge-proxy-listener.openapi.yaml"
readonly admin_suite="$script_dir/suites/edge-admin-health.openapi.yaml"

usage() {
  cat <<'EOF'
usage: run-acceptance.sh --base-url <url> --report-dir <dir>
                         [--load --i-am-authorized --vus N --duration S --max-rps R]
caps: --vus <= 500, --duration <= 3600, --max-rps <= 10000
see the header of this script and integrations/anvil/README.md
EOF
}

fail_usage() {
  printf 'run-acceptance: %s\n' "$*" >&2
  usage >&2
  exit "$EXIT_USAGE"
}

# A URL Bastion accepts: scheme, host[:port] (DNS name, IPv4 or [IPv6]) and an optional path. No
# userinfo, query, fragment, whitespace or quotes, so it is safe to embed in summary.json.
valid_url() {
  [[ "$1" =~ ^https?://([A-Za-z0-9.-]+|\[[0-9A-Fa-f:.]+\])(:[0-9]{1,5})?(/[A-Za-z0-9._~/%-]*)?$ ]]
}

positive_int_max() { # value max
  [[ "$1" =~ ^[1-9][0-9]{0,5}$ ]] && (("$1" <= "$2"))
}

base_url=""
report_dir=""
load=false
authorized=false
vus=""
duration=""
max_rps=""

while (($# > 0)); do
  case "$1" in
    --base-url | --report-dir | --vus | --duration | --max-rps)
      (($# >= 2)) || fail_usage "$1 needs a value"
      case "$1" in
        --base-url) base_url="$2" ;;
        --report-dir) report_dir="$2" ;;
        --vus) vus="$2" ;;
        --duration) duration="$2" ;;
        --max-rps) max_rps="$2" ;;
      esac
      shift 2
      ;;
    --load) load=true; shift ;;
    --i-am-authorized) authorized=true; shift ;;
    -h | --help) usage; exit 0 ;;
    *) fail_usage "unknown argument: $1" ;;
  esac
done

[[ -n "$base_url" ]] || fail_usage "--base-url is required"
[[ -n "$report_dir" ]] || fail_usage "--report-dir is required"
valid_url "$base_url" || fail_usage "--base-url must be http(s)://host[:port][/path] without credentials, query or fragment"
while [[ "$base_url" == */ && "$base_url" != *:// ]]; do base_url="${base_url%/}"; done

if [[ "$load" == true ]]; then
  [[ "$authorized" == true ]] || fail_usage "--load requires --i-am-authorized (you own the destination or are authorized to load-test it)"
  [[ -n "$vus" && -n "$duration" && -n "$max_rps" ]] || fail_usage "--load requires --vus, --duration and --max-rps"
  positive_int_max "$vus" "$MAX_VUS" || fail_usage "--vus must be an integer from 1 to $MAX_VUS"
  positive_int_max "$duration" "$MAX_DURATION" || fail_usage "--duration must be an integer from 1 to $MAX_DURATION seconds"
  positive_int_max "$max_rps" "$MAX_RPS" || fail_usage "--max-rps must be an integer from 1 to $MAX_RPS"
  [[ -n "${BASTION_ANVIL_OPENAPI:-}" ]] ||
    fail_usage "--load needs BASTION_ANVIL_OPENAPI naming real routes; the bundled suite only probes an unrouted path (HTTP 404)"
else
  [[ "$authorized" == false && -z "$vus" && -z "$duration" && -z "$max_rps" ]] ||
    fail_usage "--i-am-authorized, --vus, --duration and --max-rps are only valid with --load"
fi

suite="$bundled_suite"
suite_kind="bundled"
fail_on="transport"
if [[ -n "${BASTION_ANVIL_OPENAPI:-}" ]]; then
  [[ -f "$BASTION_ANVIL_OPENAPI" && -r "$BASTION_ANVIL_OPENAPI" ]] ||
    fail_usage "BASTION_ANVIL_OPENAPI is not a readable file: $BASTION_ANVIL_OPENAPI"
  suite="$BASTION_ANVIL_OPENAPI"
  suite_kind="custom"
  fail_on=""
fi
if [[ -n "${BASTION_ANVIL_FAIL_ON:-}" ]]; then
  [[ "$BASTION_ANVIL_FAIL_ON" =~ ^(transport|application|assertions)(,(transport|application|assertions)){0,2}$ ]] ||
    fail_usage "BASTION_ANVIL_FAIL_ON must be a comma list of transport, application, assertions"
  fail_on="$BASTION_ANVIL_FAIL_ON"
fi
admin_url="${BASTION_ANVIL_ADMIN_URL:-}"
if [[ -n "$admin_url" ]]; then
  valid_url "$admin_url" || fail_usage "BASTION_ANVIL_ADMIN_URL must be http(s)://host[:port][/path]"
  while [[ "$admin_url" == */ ]]; do admin_url="${admin_url%/}"; done
fi
if [[ -n "${BASTION_ANVIL_CA_FILE:-}" ]]; then
  [[ -f "$BASTION_ANVIL_CA_FILE" && -r "$BASTION_ANVIL_CA_FILE" ]] ||
    fail_usage "BASTION_ANVIL_CA_FILE is not a readable file: $BASTION_ANVIL_CA_FILE"
fi
[[ -r "$suite" ]] || fail_usage "suite not found: $suite"

# --- anvil binary -------------------------------------------------------------------------------
if [[ -n "${ANVIL_BIN:-}" ]]; then
  anvil_bin="$ANVIL_BIN"
  if [[ ! -x "$anvil_bin" || -d "$anvil_bin" ]]; then
    printf 'run-acceptance: ANVIL_BIN is not an executable file: %s (install: integrations/anvil/INSTALL.md)\n' "$anvil_bin" >&2
    exit "$EXIT_NO_ANVIL"
  fi
elif anvil_bin="$(command -v anvil)"; then
  :
else
  printf 'run-acceptance: the Ferrum Anvil CLI (anvil) is not installed; see integrations/anvil/INSTALL.md\n' >&2
  exit "$EXIT_NO_ANVIL"
fi

mkdir -p "$report_dir" || fail_usage "cannot create --report-dir $report_dir"
report_dir="$(cd "$report_dir" && pwd)"
log="$report_dir/run-acceptance.log"
: >"$log"

# --- throwaway Anvil profile ---------------------------------------------------------------------
data_dir=""
# shellcheck disable=SC2329 # invoked by the EXIT trap
cleanup() {
  if [[ -n "$data_dir" && -d "$data_dir" ]]; then rm -rf "$data_dir"; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

data_dir="$(mktemp -d "${TMPDIR:-/tmp}/bastion-anvil.XXXXXX")" || { echo "run-acceptance: mktemp failed" >&2; exit "$EXIT_USAGE"; }
chmod 700 "$data_dir"
export ANVIL_DATA_DIR="$data_dir"
unset ANVIL_PROFILE ANVIL_PASSPHRASE ANVIL_EXPORT_PASSPHRASE
if [[ -n "${BASTION_ANVIL_CA_FILE:-}" ]]; then
  SSL_CERT_FILE="$BASTION_ANVIL_CA_FILE"
  export SSL_CERT_FILE
  unset SSL_CERT_DIR
fi
# 64 hex characters from the kernel CSPRNG; kept in this shell only.
passphrase="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
[[ ${#passphrase} -eq 64 ]] || { echo "run-acceptance: could not generate a passphrase" >&2; exit "$EXIT_USAGE"; }

# Run anvil with the passphrase on stdin (first line). `printf` is a shell builtin, so the passphrase
# never appears in a process argument list. Returns anvil's own exit status.
anv() {
  printf '%s\n' "$passphrase" | "$anvil_bin" --passphrase-stdin "$@"
  return "${PIPESTATUS[1]}"
}

log_line() { printf '%s\n' "$*" >>"$log"; }

anvil_version="$("$anvil_bin" --version 2>/dev/null | head -n 1 || true)"
log_line "anvil: $anvil_bin ($anvil_version)"
if [[ "$anvil_version" != "anvil $PINNED_ANVIL_VERSION" ]]; then
  printf 'run-acceptance: warning: %s is not the catalog-pinned anvil %s\n' "${anvil_version:-unknown version}" "$PINNED_ANVIL_VERSION" >&2
fi

# The profile command prints a one-time recovery key on stdout: discard it (throwaway profile).
rc=0
anv profile create bastion-acceptance >/dev/null 2>>"$log" || rc=$?
if ((rc != 0)); then
  printf 'run-acceptance: could not create the throwaway Anvil profile (anvil exit %s); see %s\n' "$rc" "$log" >&2
  exit "$EXIT_USAGE"
fi

# import_suite FILE URL -> sets $ws_id. `import-spec --new-workspace` prints
# "imported N request(s) into workspace <id> (import <id>); nothing was sent"
# (crates/anvil-cli/src/specs_load.rs:105).
import_suite() {
  local file="$1" url="$2" out rc=0
  ws_id=""
  out="$(anv import-spec --new-workspace --file "$file" 2>>"$log")" || rc=$?
  printf '%s\n' "$out" >>"$log"
  if ((rc != 0)); then
    printf 'run-acceptance: anvil import-spec failed (exit %s) for %s\n' "$rc" "$file" >&2
    return "$EXIT_USAGE"
  fi
  ws_id="$(printf '%s\n' "$out" | sed -n 's/^imported \([0-9][0-9]*\) request(s) into workspace \([0-9A-Fa-f-][0-9A-Fa-f-]*\) .*/\2/p' | head -n 1)"
  if [[ -z "$ws_id" ]] || printf '%s\n' "$out" | grep -q '^imported 0 request(s)'; then
    printf 'run-acceptance: %s produced no requests (see %s)\n' "$file" "$log" >&2
    return "$EXIT_USAGE"
  fi
  # Every imported request is `{{baseUrl}}<path>`; point it at the gateway under test
  # (anvil env set, crates/anvil-cli/src/env.rs:57-88; default: the active environment).
  rc=0
  anv env set "$ws_id" baseUrl "$url" >>"$log" 2>&1 || rc=$?
  if ((rc != 0)); then
    printf 'run-acceptance: anvil env set baseUrl failed (exit %s)\n' "$rc" >&2
    return "$EXIT_USAGE"
  fi
  return 0
}

# run_suite WORKSPACE NAME FAIL_ON -> returns anvil's exit status
# (anvil run, crates/anvil-cli/src/main.rs:448-500; exit codes docs/runner.md:342-349).
run_suite() {
  local ws="$1" name="$2" dims="$3"
  local -a args=(run "$ws" --folder / --continue-on-failure --no-history -q
    --json "$report_dir/$name.json" --junit "$report_dir/$name.junit.xml" --html "$report_dir/$name.html")
  if [[ -n "$dims" ]]; then args+=(--fail-on "$dims"); fi
  log_line "--- anvil ${args[*]}"
  anv "${args[@]}" >>"$log" 2>&1
}

normalize() { # map anvil exit status to 0..3
  case "$1" in
    0 | 1 | 2 | 3) printf '%s' "$1" ;;
    *) printf '1' ;;
  esac
}

worst() { # most severe of two normalized codes: 3 > 2 > 1 > 0
  if (($1 == 3 || $2 == 3)); then printf '3'
  elif (($1 == 2 || $2 == 2)); then printf '2'
  elif (($1 == 1 || $2 == 1)); then printf '1'
  else printf '0'; fi
}

final=0
proxy_raw="not-run"
admin_raw="not-run"
load_raw="not-run"
load_rate=""
load_chain=""

# --- proxy suite -------------------------------------------------------------------------------
rc=0
import_suite "$suite" "$base_url" || rc=$?
if ((rc != 0)); then exit "$EXIT_USAGE"; fi
proxy_ws="$ws_id"
rc=0
run_suite "$proxy_ws" proxy-acceptance "$fail_on" || rc=$?
proxy_raw="$rc"
final="$(worst "$final" "$(normalize "$rc")")"

# --- admin health suite (optional) -----------------------------------------------------------------
if [[ -n "$admin_url" ]]; then
  rc=0
  import_suite "$admin_suite" "$admin_url" || rc=$?
  if ((rc != 0)); then exit "$EXIT_USAGE"; fi
  rc=0
  run_suite "$ws_id" admin-health "" || rc=$?
  admin_raw="$rc"
  final="$(worst "$final" "$(normalize "$rc")")"
fi

# --- bounded load test (optional) --------------------------------------------------------------
# Request ids come from the acceptance report (.iterations[].steps[].request_id), in run order.
request_ids() {
  local report="$1"
  if command -v jq >/dev/null 2>&1; then
    jq -r 'reduce (.iterations[0].steps[]?.request_id // empty) as $r ([]; if index([$r]) then . else . + [$r] end) | .[]' "$report"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -I -c 'import json,sys
seen=[]
for s in json.load(open(sys.argv[1]))["iterations"][0]["steps"]:
    r=s.get("request_id")
    if r and r not in seen:
        seen.append(r); print(r)' "$report"
  else
    return 1
  fi
}

if [[ "$load" == true ]]; then
  if ((final != 0)); then
    load_raw="skipped-acceptance-failed"
    printf 'run-acceptance: acceptance did not pass (exit %s); the load test was not started\n' "$final" >&2
  else
    ids=()
    while IFS= read -r line; do
      [[ "$line" =~ ^[0-9A-Fa-f-]+$ ]] && ids+=("$line")
    done < <(request_ids "$report_dir/proxy-acceptance.json" || true)
    if ((${#ids[@]} == 0)); then
      printf 'run-acceptance: no request ids in proxy-acceptance.json (needs jq or python3)\n' >&2
      exit "$EXIT_USAGE"
    fi
    if ((${#ids[@]} > MAX_CHAIN)); then
      printf 'run-acceptance: the suite has %s requests; a load iteration chains at most %s\n' "${#ids[@]}" "$MAX_CHAIN" >&2
      exit "$EXIT_USAGE"
    fi
    load_chain="${#ids[@]}"
    # Each iteration sends every request of the suite once, so requests/s = rate * chain length.
    load_rate=$((max_rps / ${#ids[@]}))
    if ((load_rate < 1)); then
      printf 'run-acceptance: --max-rps %s is below one iteration per second for %s requests per iteration\n' "$max_rps" "${#ids[@]}" >&2
      exit "$EXIT_USAGE"
    fi
    create_args=(load create "$proxy_ws" bastion-load)
    for id in "${ids[@]}"; do create_args+=(--request "$id"); done
    create_args+=(--rate "$load_rate" --max-in-flight "$vus" --duration "$duration" --abort-failure-pct "$ABORT_FAILURE_PCT")
    log_line "--- anvil ${create_args[*]}"
    rc=0
    anv "${create_args[@]}" >>"$log" 2>&1 || rc=$?
    if ((rc != 0)) || grep -q 'refused for load' "$log"; then
      printf 'run-acceptance: anvil refused the load plan (exit %s); see %s\n' "$rc" "$log" >&2
      exit "$EXIT_USAGE"
    fi
    log_line "--- anvil load run $proxy_ws bastion-load --i-am-authorized"
    rc=0
    anv load run "$proxy_ws" bastion-load --i-am-authorized \
      --json "$report_dir/load.json" --html "$report_dir/load.html" --csv "$report_dir/load.csv" >>"$log" 2>&1 || rc=$?
    load_raw="$rc"
    final="$(worst "$final" "$(normalize "$rc")")"
  fi
fi

json_str() { # value (validated or fixed strings only) -> JSON string or null
  if [[ -z "$1" ]]; then printf 'null'; else printf '"%s"' "$1"; fi
}

json_code() { # raw anvil exit status -> JSON number, or a string such as "not-run"
  if [[ "$1" =~ ^[0-9]+$ ]]; then printf '%s' "$1"; else json_str "$1"; fi
}

{
  printf '{\n'
  printf '  "apiVersion": "bastion.ferrumedge.com/v1alpha1",\n'
  printf '  "kind": "AnvilAcceptanceSummary",\n'
  printf '  "anvilVersion": %s,\n' "$(json_str "${anvil_version#anvil }")"
  printf '  "baseUrl": %s,\n' "$(json_str "$base_url")"
  printf '  "adminUrl": %s,\n' "$(json_str "$admin_url")"
  printf '  "suite": %s,\n' "$(json_str "$suite_kind")"
  printf '  "proxyFailOn": %s,\n' "$(json_str "${fail_on:-transport,application,assertions}")"
  printf '  "exitCodes": {"proxyAcceptance": %s, "adminHealth": %s, "load": %s},\n' \
    "$(json_code "$proxy_raw")" "$(json_code "$admin_raw")" "$(json_code "$load_raw")"
  printf '  "load": {"requested": %s, "vus": %s, "durationSeconds": %s, "maxRps": %s, "requestsPerIteration": %s, "iterationRate": %s},\n' \
    "$load" "${vus:-null}" "${duration:-null}" "${max_rps:-null}" "${load_chain:-null}" "${load_rate:-null}"
  printf '  "exitCode": %s\n' "$final"
  printf '}\n'
} >"$report_dir/summary.json"

printf 'run-acceptance: exit %s (proxy suite: %s, admin health: %s, load: %s); reports in %s\n' \
  "$final" "$proxy_raw" "$admin_raw" "$load_raw" "$report_dir" >&2
exit "$final"
