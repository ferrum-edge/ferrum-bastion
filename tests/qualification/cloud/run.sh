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
# Environment (all non-secret identifiers; credentials come from the ambient OIDC/ADC session):
#   QUAL_MODE            qualify | teardown (teardown defaults to recovery mode requiring
#                        QUAL_EXPECTED_PREPARE_JSON unless QUAL_MODE=qualify is set explicitly)
#   QUAL_PROVIDER        aws | azure | gcp
#   QUAL_REGION          cloud region (for example eu-west-1, westeurope, europe-west1)
#   QUAL_TTL_MINUTES     30 | 60 | 90 | 120
#   QUAL_AUTHORIZATION   must equal: I authorize billable <provider> resources in <region> for <ttl> minutes
#   QUAL_RUN_LABEL       unique run label, [a-z0-9-], at most 20 characters (for example bq-<run id>)
#   QUAL_WORK            work directory (default tests/qualification/cloud/.work/<label>)
#   QUAL_BASTION         ferrum-bastion binary (default: on PATH)
#   QUAL_EXPECTED_PREPARE_JSON  path to original run's prepare.json (required for recovery teardown)
#   QUAL_TEARDOWN_LOCK_WAIT     seconds teardown waits on an active/orphaned lock (default: 90)
#   QUAL_TEARDOWN_TERM_GRACE    seconds after first SIGINT before escalating to SIGTERM on an
#                               orphaned worker (default: 70, covering Bastion's 60s interrupt grace)
#   aws:   QUAL_STATE_BUCKET, QUAL_STATE_REGION
#   azure: QUAL_STATE_RESOURCE_GROUP, QUAL_STATE_ACCOUNT, QUAL_STATE_CONTAINER (ARM_* for OIDC)
#   gcp:   QUAL_STATE_BUCKET, QUAL_PROJECT_ID (ADC / GOOGLE_OAUTH_ACCESS_TOKEN or gcloud auth;
#          optional QUAL_GCS_IMPERSONATE_SERVICE_ACCOUNT, QUAL_GCS_IMPERSONATE_DELEGATES comma list)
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
WORK=$(python3 -I -c 'import os, sys; print(os.path.abspath(sys.argv[1]))' "$WORK")
BASTION="${QUAL_BASTION:-ferrum-bastion}"
case "$BASTION" in
  */*) BASTION=$(python3 -I -c 'import os, sys; print(os.path.abspath(sys.argv[1]))' "$BASTION") ;;
esac
if [ -n "${QUAL_EXPECTED_PREPARE_JSON:-}" ]; then
  QUAL_EXPECTED_PREPARE_JSON=$(python3 -I -c 'import os, sys; print(os.path.abspath(sys.argv[1]))' "$QUAL_EXPECTED_PREPARE_JSON")
  export QUAL_EXPECTED_PREPARE_JSON
fi
ENV_NAME=qual
STEPS="$WORK/steps.tsv"

log() { printf '[cloud-qualification] %s\n' "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }

# Where to look for leftovers of this run in a cloud console, for every message that asks for it. Both
# searches are needed: some resources, such as a Google Cloud router and its NAT, take no labels.
leftovers() {
  local name="${LABEL}-qual" gcp_prefix aws_names
  gcp_prefix="${name:0:24}"
  gcp_prefix="${gcp_prefix%-}"
  aws_names="$name, ${name}-*"
  # The AWS fleet module shortens a name over 18 characters for the load balancer and others.
  if [ "${#name}" -gt 18 ]; then
    aws_names="$aws_names and ${name:0:11}-$(python3 -I -c 'import hashlib, sys; print(hashlib.sha1(sys.argv[1].encode()).hexdigest()[:6])' "$name")-*"
  fi
  printf '%s' "label bastion-qualification=$LABEL and, in a second search because some have no labels, with these names (GCP address ${gcp_prefix}-edge and ${gcp_prefix}-*, Azure resource group $LABEL, AWS $aws_names)"
}

check_inputs() {
  case "${QUAL_MODE:-}" in ""|qualify|teardown) ;; *) die "QUAL_MODE must be qualify or teardown (got '${QUAL_MODE}')" ;; esac
  case "$PROVIDER" in aws|azure|gcp) ;; *) die "QUAL_PROVIDER must be aws, azure or gcp" ;; esac
  [[ "$REGION" =~ ^[a-z][a-z0-9-]{2,30}$ ]] || die "QUAL_REGION is not a region name"
  case "$TTL" in 30|60|90|120) ;; *) die "QUAL_TTL_MINUTES must be 30, 60, 90 or 120" ;; esac
  [[ "$LABEL" =~ ^[a-z][a-z0-9-]{2,19}$ ]] || die "QUAL_RUN_LABEL must match ^[a-z][a-z0-9-]{2,19}$"
  if [ -n "${QUAL_TEARDOWN_LOCK_WAIT:-}" ] && ! [[ "$QUAL_TEARDOWN_LOCK_WAIT" =~ ^[0-9]+$ ]]; then
    die "QUAL_TEARDOWN_LOCK_WAIT must be a non-negative integer"
  fi
  if [ -n "${QUAL_TEARDOWN_TERM_GRACE:-}" ] && ! [[ "$QUAL_TEARDOWN_TERM_GRACE" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
    die "QUAL_TEARDOWN_TERM_GRACE must be a non-negative number"
  fi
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

# state_status PULL_FILE SHOW_FILE: distinguish an absent remote state object (`absent`, e.g. empty
# `tofu state pull` when pointing at a different backend or key) from a present empty state
# (`empty`) or one still holding managed resources (`non-empty`).
state_status() {
  python3 -I - "$1" "$2" <<'PY'
import json, sys
pull_path, show_path = sys.argv[1], sys.argv[2]
raw = open(pull_path, "rb").read().strip()
if not raw:
    print("absent")
    sys.exit(0)
try:
    pulled = json.loads(raw.decode("utf-8"))
except Exception as e:
    sys.exit(f"[cloud-qualification] FAIL: invalid state pull JSON in {pull_path}: {e}")
if not isinstance(pulled, dict) or not pulled.get("lineage") or not isinstance(pulled.get("serial"), int):
    print("absent")
    sys.exit(0)
def walk(m):
    for r in m.get("resources", []):
        if r.get("mode") == "managed":
            yield r["address"]
    for c in m.get("child_modules", []):
        yield from walk(c)
doc = json.load(open(show_path))
if any(walk(doc.get("values", {}).get("root_module", {}))):
    print("non-empty")
else:
    print("empty")
PY
}

# Serialize prepare, provision, deploy and teardown on the same $WORK directory using an OS-managed
# advisory lock (`fcntl.flock`) on a persistent lock file whose descriptor is inherited by the
# worker process group (`pass_fds=(fd,)`, `start_new_session=True`).
# - Even if the outer wrapper is killed while the worker/Bastion/OpenTofu is still running, the
#   inherited descriptor keeps the advisory lock held until the actual worker exits (preventing
#   concurrent prepare/provision/destroy races).
# - Catchable termination signals are forwarded to the worker's process group and awaited.
# - When `interrupt_on_busy=1` (used by teardown after recovery validation), teardown sends SIGINT
#   (and later SIGTERM after a grace window measured from the first SIGINT) ONLY when the lock
#   record proves the holder is an orphaned `_provision` or `_deploy` of this exact run
#   (`wrapperPid` is dead, meaning its supervising lock wrapper was killed). Live supervised
#   workers (even when started by a detached launcher that exited) and other operations (such as an
#   active teardown or prepare) are never signaled; teardown waits or fails cleanly.
with_work_lock() {
  local wait_secs=$1 interrupt_on_busy=$2 subcmd=$3
  check_inputs
  mkdir -p "$WORK"
  chmod 0700 "$WORK"
  local lock_file="$WORK/.qual.lock"
  # Replace the outer Bash process with the Python lock supervisor so the caller's PID IS
  # wrapperPid: SIGINT/SIGTERM sent to the launched run.sh PID enters coordinate_signal()
  # directly, and SIGKILL immediately marks wrapperPid dead for orphan recovery.
  _QUAL_LOCKED=1 exec python3 -I -c '
import errno, fcntl, json, os, signal, subprocess, sys, time

lock_path, wait_secs, interrupt_on_busy, prog, subcmd, label = (
    sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5],
    sys.argv[6],
)
fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
os.set_inheritable(fd, True)

def read_holder():
    try:
        raw = open(lock_path, "r", encoding="utf-8").read().strip()
        return json.loads(raw) if raw.startswith("{") else {"pid": raw or "unknown"}
    except Exception:
        return {}

def pid_dead(p):
    if not isinstance(p, int) or p <= 1:
        return False
    try:
        os.kill(p, 0)
        return False
    except ProcessLookupError:
        return True
    except PermissionError:
        return False

start = time.monotonic()
deadline = start + wait_secs
raw_grace = os.environ.get("QUAL_TEARDOWN_TERM_GRACE", "").strip()
# Default 70s = Bastion'\''s 60s INTERRUPT_GRACE (cli/src/runner.rs) + 10s shutdown margin so a
# second signal never cuts short OpenTofu'\''s state-persistence window after the first SIGINT.
term_grace = float(raw_grace) if raw_grace else 70.0
sig_lock_path = lock_path + ".signal.lock"
sig_state_path = lock_path + ".signal.state"

def coordinate_signal(worker_key, pgid, explicit_signum=None):
    # Serialize signal delivery across supervised wrapper forwarding AND concurrent/repeated
    # recovery contenders using system-wide monotonic time, so at most one initial interrupt and
    # one post-grace escalation ever reach Bastion/OpenTofu for a given worker identity.
    sfd = os.open(sig_lock_path, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(sfd, fcntl.LOCK_EX)
        state = {}
        try:
            raw = open(sig_state_path, "r", encoding="utf-8").read().strip()
            if raw.startswith("{"):
                state = json.loads(raw)
        except Exception:
            state = {}
        if state.get("workerKey") != worker_key:
            state = {"workerKey": worker_key, "firstIntAt": None, "termSentAt": None}
        now_mono = time.monotonic()

        def write_state():
            tmp = sig_state_path + ".tmp"
            tfd = os.open(tmp, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
            with os.fdopen(tfd, "w", encoding="utf-8") as fh:
                json.dump(state, fh)
                fh.flush()
                os.fsync(fh.fileno())
            os.replace(tmp, sig_state_path)

        if state.get("firstIntAt") is None:
            state["firstIntAt"] = now_mono
            write_state()
            sig_to_send = explicit_signum if explicit_signum is not None else signal.SIGINT
            try:
                os.killpg(pgid, sig_to_send)
            except (ProcessLookupError, PermissionError):
                pass
        elif state.get("termSentAt") is None and (now_mono - float(state["firstIntAt"])) >= term_grace:
            state["termSentAt"] = now_mono
            write_state()
            try:
                os.killpg(pgid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass
    finally:
        os.close(sfd)

while True:
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        break
    except OSError as e:
        if e.errno not in (errno.EACCES, errno.EAGAIN):
            raise
        holder = read_holder()
        pgid = holder.get("pgid")
        now = time.monotonic()
        orphaned = pid_dead(holder.get("wrapperPid"))
        can_interrupt = (
            interrupt_on_busy
            and isinstance(pgid, int)
            and pgid > 0
            and holder.get("label") == label
            and holder.get("operation") in ("_provision", "_deploy")
            and orphaned
        )
        if can_interrupt:
            wkey = f"{holder.get('\''label'\'')}:{holder.get('\''operation'\'')}:{pgid}:{holder.get('\''wrapperPid'\'')}"
            coordinate_signal(wkey, pgid)
        if now >= deadline:
            sys.exit(
                f"[cloud-qualification] FAIL: another cloud-qualification operation holds "
                f"{lock_path} ({holder or '\''unknown'\''})"
            )
        time.sleep(0.2)

try:
    os.unlink(sig_state_path)
except FileNotFoundError:
    pass

signal.signal(signal.SIGINT, signal.SIG_DFL)
signal.signal(signal.SIGTERM, signal.SIG_DFL)
proc = subprocess.Popen([prog, subcmd], pass_fds=(fd,), start_new_session=True)
my_wrapper_pid = os.getpid()
my_worker_key = f"{label}:{subcmd}:{proc.pid}:{my_wrapper_pid}"
os.ftruncate(fd, 0)
os.lseek(fd, 0, os.SEEK_SET)
os.write(
    fd,
    (
        json.dumps(
            {
                "operation": subcmd,
                "label": label,
                "pid": proc.pid,
                "pgid": proc.pid,
                "wrapperPid": my_wrapper_pid,
            }
        )
        + "\n"
    ).encode(),
)

def forward(signum, _frame):
    coordinate_signal(my_worker_key, proc.pid, explicit_signum=signum)

signal.signal(signal.SIGINT, forward)
signal.signal(signal.SIGTERM, forward)
rc = proc.wait()
sys.exit(rc)
' "$lock_file" "$wait_secs" "$interrupt_on_busy" "$0" "$subcmd" "$LABEL"
}

# Run OpenTofu audit commands with the exact same workspace/CLI-arg sanitization Bastion's runner
# applies (`TF_WORKSPACE=default`, clearing `TF_DATA_DIR` and `TF_CLI_ARGS*`).
tofu_clean() {
  local -a unset_args=()
  local v
  while IFS='=' read -r v _; do
    case "$v" in
      TF_WORKSPACE|TF_DATA_DIR|TF_CLI_ARGS|TF_CLI_ARGS_*) unset_args+=(-u "$v") ;;
    esac
  done < <(env)
  if [ "${#unset_args[@]}" -gt 0 ]; then
    env "${unset_args[@]}" TF_WORKSPACE=default tofu "$@"
  else
    env TF_WORKSPACE=default tofu "$@"
  fi
}

# Validate recovery binding requirements BEFORE entering the lock wrapper so an invalid or missing
# recovery prepare.json can never signal or contend with a live worker.
validate_teardown_prelock() {
  check_inputs
  local eff_mode="${QUAL_MODE:-teardown}"
  if [ "$eff_mode" != qualify ]; then
    [ -n "${QUAL_EXPECTED_PREPARE_JSON:-}" ] && [ -f "$QUAL_EXPECTED_PREPARE_JSON" ] \
      || die "recovery teardown (QUAL_MODE=${QUAL_MODE:-<unset>}) requires QUAL_EXPECTED_PREPARE_JSON pointing to the original run's prepare.json artifact so the remote backend locator is verified before teardown (set QUAL_MODE=qualify only for in-run teardown)"
    if [ -f "$WORK/prepare.json" ]; then
      python3 -I - "$QUAL_EXPECTED_PREPARE_JSON" "$WORK/prepare.json" <<'PY'
import json, sys
exp = json.load(open(sys.argv[1]))
got = json.load(open(sys.argv[2]))
for k in ("provider", "region", "label", "backend"):
    if exp.get(k) != got.get(k):
        sys.exit(
            f"[cloud-qualification] FAIL: teardown backend/target does not match original run's "
            f"prepare.json ({k}: expected={exp.get(k)!r}, configured={got.get(k)!r})"
        )
PY
    fi
  fi
}

# check_remote_state_exists PREPARE_JSON: read-only provider lookup verifying that the remote state
# object actually exists BEFORE invoking `bastion destroy` or `tofu init`/`tofu state pull` (which
# can initialize a new empty remote state on Azure/GCS/S3 when pointed at a missing key).
# Follows OpenTofu's backend-native credential precedence:
#   - s3: AWS_* / shared credentials / STS via aws CLI
#   - gcs: GOOGLE_OAUTH_ACCESS_TOKEN -> GOOGLE_BACKEND_CREDENTIALS -> GOOGLE_CREDENTIALS -> ADC ->
#          gcloud storage (honoring backend config / GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT /
#          GOOGLE_IMPERSONATE_SERVICE_ACCOUNT, and HCL impersonate_service_account_delegates)
#   - azurerm: ARM_OIDC_TOKEN -> ARM_OIDC_TOKEN_FILE_PATH -> AZURE_FEDERATED_TOKEN_FILE ->
#              ARM_OIDC_TOKEN_FILE -> GitHub OIDC -> az CLI
# Prints `present` or `absent`; exits non-zero on transport/auth/config errors.
check_remote_state_exists() {
  python3 -I - "$1" <<'PY'
import json, os, subprocess, sys, tempfile, urllib.error, urllib.parse, urllib.request

prep_path = sys.argv[1]
meta = json.load(open(prep_path))
backend = meta.get("backend") or {}
btype = backend.get("type", "")
cfg = backend.get("config") or {}

def run_cmd(argv, env=None):
    try:
        return subprocess.run(argv, capture_output=True, text=True, env=env)
    except FileNotFoundError:
        sys.exit(f"[cloud-qualification] FAIL: required CLI not found on PATH: {argv[0]}")

if btype == "s3":
    bucket, key, region = cfg.get("bucket", ""), cfg.get("key", ""), cfg.get("region", "")
    if not (bucket and key and region):
        sys.exit("[cloud-qualification] FAIL: incomplete S3 backend locator in prepare.json")
    proc = run_cmd(["aws", "s3api", "head-object", "--bucket", bucket, "--key", key, "--region", region])
    if proc.returncode == 0:
        print("present")
        sys.exit(0)
    err = (proc.stderr or "") + "\n" + (proc.stdout or "")
    low = err.lower()
    if any(tok in low for tok in ("404", "not found", "nosuchkey", "nosuchbucket")):
        print("absent")
        sys.exit(0)
    sys.exit(f"[cloud-qualification] FAIL: aws s3api head-object failed: {err.strip()}")

if btype == "gcs":
    bucket, prefix = cfg.get("bucket", ""), cfg.get("prefix", "").rstrip("/")
    if not (bucket and prefix):
        sys.exit("[cloud-qualification] FAIL: incomplete GCS backend locator in prepare.json")
    obj_name = f"{prefix}/default.tfstate"
    impersonate_sa = (
        str(cfg.get("impersonate_service_account") or "").strip()
        or os.environ.get("GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT", "").strip()
        or os.environ.get("GOOGLE_IMPERSONATE_SERVICE_ACCOUNT", "").strip()
    )
    raw_delegates = cfg.get("impersonate_service_account_delegates") or []
    impersonate_delegates = (
        [str(d).strip() for d in raw_delegates if str(d).strip()]
        if isinstance(raw_delegates, list)
        else []
    )

    def gcs_impersonate_token(base_tok):
        payload = {"scope": ["https://www.googleapis.com/auth/devstorage.read_only"]}
        if impersonate_delegates:
            payload["delegates"] = [
                d if d.startswith("projects/") else f"projects/-/serviceAccounts/{d}"
                for d in impersonate_delegates
            ]
        iam_url = (
            f"https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/"
            f"{urllib.parse.quote(impersonate_sa, safe='')}:generateAccessToken"
        )
        req = urllib.request.Request(
            iam_url,
            data=json.dumps(payload).encode("utf-8"),
            headers={
                "Authorization": f"Bearer {base_tok}",
                "Content-Type": "application/json",
            },
        )
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                doc = json.loads(resp.read().decode("utf-8"))
                tok = doc.get("accessToken", "").strip()
                if tok:
                    return tok
        except urllib.error.HTTPError as he:
            sys.exit(
                f"[cloud-qualification] FAIL: IAM impersonation for {impersonate_sa} failed with HTTP {he.code}"
            )
        except urllib.error.URLError as ue:
            sys.exit(
                f"[cloud-qualification] FAIL: IAM impersonation for {impersonate_sa} failed: {ue.reason}"
            )
        sys.exit(
            f"[cloud-qualification] FAIL: IAM impersonation for {impersonate_sa} returned no accessToken"
        )

    def gcs_lookup_with_token(tok):
        if impersonate_sa:
            tok = gcs_impersonate_token(tok)
        url = (
            f"https://storage.googleapis.com/storage/v1/b/"
            f"{urllib.parse.quote(bucket, safe='')}/o/{urllib.parse.quote(obj_name, safe='')}"
        )
        req = urllib.request.Request(url, headers={"Authorization": f"Bearer {tok}"})
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                if resp.status == 200:
                    print("present")
                    sys.exit(0)
        except urllib.error.HTTPError as he:
            if he.code == 404:
                print("absent")
                sys.exit(0)
            sys.exit(f"[cloud-qualification] FAIL: GCS object lookup failed with HTTP {he.code}")
        except urllib.error.URLError as ue:
            sys.exit(f"[cloud-qualification] FAIL: GCS object lookup failed: {ue.reason}")
        sys.exit("[cloud-qualification] FAIL: unexpected GCS object lookup response")

    def gcs_describe_with_gcloud(env, label):
        if impersonate_sa and impersonate_delegates:
            sys.exit(
                f"[cloud-qualification] FAIL: GCS lookup with {label} requires ADC token exchange "
                f"when impersonate_service_account_delegates is configured"
            )
        obj_uri = f"gs://{bucket}/{obj_name}"
        argv = ["gcloud", "storage", "objects", "describe", obj_uri, "--format=value(name)"]
        if impersonate_sa:
            argv.append(f"--impersonate-service-account={impersonate_sa}")
        proc = run_cmd(argv, env=env)
        if proc.returncode == 0 and proc.stdout.strip():
            print("present")
            sys.exit(0)
        err = (proc.stderr or "") + "\n" + (proc.stdout or "")
        low = err.lower()
        if any(tok in low for tok in ("matched no objects", "not found", "404", "does not exist")):
            print("absent")
            sys.exit(0)
        sys.exit(f"[cloud-qualification] FAIL: GCS lookup with {label} failed: {err.strip()}")

    def gcs_lookup_with_cred_value(raw_val, var_name):
        with tempfile.TemporaryDirectory() as td:
            if os.path.isfile(raw_val):
                cred_path = raw_val
            elif raw_val.lstrip().startswith("{"):
                cred_path = os.path.join(td, "cred.json")
                fd = os.open(cred_path, os.O_CREAT | os.O_WRONLY | os.O_TRUNC, 0o600)
                with os.fdopen(fd, "w", encoding="utf-8") as cf:
                    cf.write(raw_val)
            else:
                sys.exit(f"[cloud-qualification] FAIL: {var_name} is neither an existing file nor JSON")
            env = dict(os.environ)
            env["GOOGLE_APPLICATION_CREDENTIALS"] = cred_path
            env["CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE"] = cred_path
            adc = run_cmd(["gcloud", "auth", "application-default", "print-access-token"], env=env)
            if adc.returncode == 0 and adc.stdout.strip():
                gcs_lookup_with_token(adc.stdout.strip())
            gcs_describe_with_gcloud(env, var_name)

    # OpenTofu 1.13.11 GCS backend credential precedence (internal/backend/remote-state/gcs):
    # 1. GOOGLE_OAUTH_ACCESS_TOKEN (access_token default, checked before credentials)
    token = os.environ.get("GOOGLE_OAUTH_ACCESS_TOKEN", "").strip()
    if token:
        gcs_lookup_with_token(token)
    # 2. GOOGLE_BACKEND_CREDENTIALS, then GOOGLE_CREDENTIALS
    for cred_var in ("GOOGLE_BACKEND_CREDENTIALS", "GOOGLE_CREDENTIALS"):
        val = os.environ.get(cred_var, "").strip()
        if val:
            gcs_lookup_with_cred_value(val, cred_var)
    # 3. Ambient ADC
    adc = run_cmd(["gcloud", "auth", "application-default", "print-access-token"])
    if adc.returncode == 0 and adc.stdout.strip():
        gcs_lookup_with_token(adc.stdout.strip())
    # 4. Active gcloud account fallback
    gcs_describe_with_gcloud(None, "gcloud storage")

if btype == "azurerm":
    account = cfg.get("storage_account_name", "")
    container = cfg.get("container_name", "")
    key = cfg.get("key", "")
    if not (account and container and key):
        sys.exit("[cloud-qualification] FAIL: incomplete azurerm backend locator in prepare.json")
    client_id = os.environ.get("ARM_CLIENT_ID", "") or os.environ.get("AZURE_CLIENT_ID", "")
    tenant_id = os.environ.get("ARM_TENANT_ID", "") or os.environ.get("AZURE_TENANT_ID", "")
    assertion = os.environ.get("ARM_OIDC_TOKEN", "").strip()
    if not assertion:
        for file_var in ("ARM_OIDC_TOKEN_FILE_PATH", "AZURE_FEDERATED_TOKEN_FILE", "ARM_OIDC_TOKEN_FILE"):
            token_file = os.environ.get(file_var, "").strip()
            if token_file:
                try:
                    assertion = open(token_file, "r", encoding="utf-8").read().strip()
                except Exception as e:
                    sys.exit(f"[cloud-qualification] FAIL: cannot read {file_var} {token_file}: {e}")
                break
    oidc_url = os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL", "")
    oidc_tok = os.environ.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "")
    if not assertion and os.environ.get("ARM_USE_OIDC") == "true" and oidc_url and oidc_tok:
        sep = "&" if "?" in oidc_url else "?"
        req1 = urllib.request.Request(
            f"{oidc_url}{sep}audience=api://AzureADTokenExchange",
            headers={"Authorization": f"Bearer {oidc_tok}"},
        )
        with urllib.request.urlopen(req1, timeout=15) as r1:
            assertion = json.loads(r1.read().decode())["value"]
    if assertion and client_id and tenant_id:
        body = urllib.parse.urlencode({
            "grant_type": "client_credentials",
            "client_id": client_id,
            "client_assertion_type": "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
            "client_assertion": assertion,
            "scope": "https://storage.azure.com/.default",
        }).encode()
        req2 = urllib.request.Request(
            f"https://login.microsoftonline.com/{tenant_id}/oauth2/v2.0/token",
            data=body,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        with urllib.request.urlopen(req2, timeout=15) as r2:
            access_token = json.loads(r2.read().decode())["access_token"]
        blob_url = f"https://{account}.blob.core.windows.net/{urllib.parse.quote(container)}/{urllib.parse.quote(key, safe='/')}"
        req3 = urllib.request.Request(
            blob_url,
            method="HEAD",
            headers={"Authorization": f"Bearer {access_token}", "x-ms-version": "2020-10-02"},
        )
        try:
            with urllib.request.urlopen(req3, timeout=15) as r3:
                if r3.status == 200:
                    print("present")
                    sys.exit(0)
        except urllib.error.HTTPError as he:
            if he.code == 404:
                print("absent")
                sys.exit(0)
            sys.exit(f"[cloud-qualification] FAIL: Azure blob HEAD failed with HTTP {he.code}")
        sys.exit("[cloud-qualification] FAIL: unexpected Azure blob HEAD response")
    proc = run_cmd([
        "az", "storage", "blob", "exists", "--auth-mode", "login",
        "--account-name", account, "--container-name", container,
        "--name", key, "--output", "tsv",
    ])
    if proc.returncode == 0:
        val = proc.stdout.strip().lower()
        if val == "true":
            print("present")
            sys.exit(0)
        if val == "false":
            print("absent")
            sys.exit(0)
    err = (proc.stderr or "") + "\n" + (proc.stdout or "")
    if "containernotfound" in err.lower() or "blobnotfound" in err.lower():
        print("absent")
        sys.exit(0)
    sys.exit(f"[cloud-qualification] FAIL: az storage blob exists failed: {err.strip()}")

sys.exit(f"[cloud-qualification] FAIL: unsupported backend type in prepare.json: {btype!r}")
PY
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
if os.environ.get("QUAL_PROVIDER") == "gcp":
    imp_sa = os.environ.get("QUAL_GCS_IMPERSONATE_SERVICE_ACCOUNT", "").strip()
    imp_del_raw = os.environ.get("QUAL_GCS_IMPERSONATE_DELEGATES", "").strip()
    extra_lines = []
    if imp_sa:
        if not re.fullmatch(r"[A-Za-z0-9._:@/-]+", imp_sa):
            sys.exit("[cloud-qualification] FAIL: QUAL_GCS_IMPERSONATE_SERVICE_ACCOUNT has unexpected characters")
        extra_lines.append(f'                impersonate_service_account: {json.dumps(imp_sa)}')
    if imp_del_raw:
        delegates = [d.strip() for d in imp_del_raw.split(",") if d.strip()]
        for d in delegates:
            if not re.fullmatch(r"[A-Za-z0-9._:@/-]+", d):
                sys.exit("[cloud-qualification] FAIL: QUAL_GCS_IMPERSONATE_DELEGATES has unexpected characters")
        if delegates:
            extra_lines.append(f'                impersonate_service_account_delegates: {json.dumps(delegates)}')
    if extra_lines:
        marker = '                prefix: "bastion-qualification/'
        lines = text.splitlines()
        out_lines = []
        inserted = False
        for ln in lines:
            out_lines.append(ln)
            if not inserted and ln.startswith(marker):
                out_lines.extend(extra_lines)
                inserted = True
        text = "\n".join(out_lines) + "\n"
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
  local stack_sha lock_sha tmp_out="$WORK/prepare.json.tmp"
  stack_sha=$(file_sha256 "$WORK/ferrum-stack.yaml")
  lock_sha=$(file_sha256 "$WORK/ferrum-stack.lock")
  python3 -I - "$WORK/ferrum-stack.yaml" "$tmp_out" "$PROVIDER" "$REGION" "$TTL" "$LABEL" "$stack_sha" "$lock_sha" <<'PY'
import json, re, sys
stack_path, dst, provider, region, ttl, label, stack_sha, lock_sha = sys.argv[1:9]
lines = open(stack_path).read().splitlines()
backend_type = ""
backend_cfg = {}
in_backend = False
in_cfg = False
backend_indent = 0
cfg_indent = 0
list_key = None
list_key_indent = 0

def parse_yaml_value(raw):
    raw = raw.strip()
    if not raw:
        return None
    if raw.startswith("[") and raw.endswith("]"):
        try:
            parsed = json.loads(raw)
            if isinstance(parsed, list):
                return parsed
        except Exception:
            inner = raw[1:-1].strip()
            if not inner:
                return []
            return [p.strip().strip('"').strip("'") for p in inner.split(",") if p.strip()]
    if raw in ("true", "false"):
        return raw == "true"
    if re.fullmatch(r"-?[0-9]+", raw):
        return int(raw)
    if (raw.startswith('"') and raw.endswith('"')) or (raw.startswith("'") and raw.endswith("'")):
        try:
            if raw.startswith('"'):
                return json.loads(raw)
        except Exception:
            pass
        return raw[1:-1]
    return raw

for line in lines:
    stripped = line.strip()
    if not stripped or stripped.startswith("#"):
        continue
    indent = len(line) - len(line.lstrip(" "))
    if stripped == "backend:":
        in_backend = True
        in_cfg = False
        list_key = None
        backend_indent = indent
        continue
    if in_backend:
        if indent <= backend_indent:
            in_backend = False
            in_cfg = False
            list_key = None
            continue
        if stripped.startswith("type:"):
            backend_type = str(parse_yaml_value(stripped.split(":", 1)[1]) or "")
            in_cfg = False
            list_key = None
        elif stripped == "config:":
            in_cfg = True
            list_key = None
            cfg_indent = indent
        elif in_cfg:
            if indent <= cfg_indent:
                in_cfg = False
                list_key = None
            elif list_key is not None and indent > list_key_indent and stripped.startswith("- "):
                backend_cfg[list_key].append(parse_yaml_value(stripped[2:]))
            elif ":" in stripped:
                list_key = None
                k, v = stripped.split(":", 1)
                k = k.strip()
                parsed = parse_yaml_value(v)
                if parsed is None:
                    backend_cfg[k] = []
                    list_key = k
                    list_key_indent = indent
                else:
                    backend_cfg[k] = parsed
with open(dst, "w") as f:
    json.dump({
        "backend": {"type": backend_type, "config": backend_cfg},
        "label": label,
        "lockSha256": lock_sha,
        "provider": provider,
        "region": region,
        "stackSha256": stack_sha,
        "ttl": ttl,
    }, f, indent=2, sort_keys=True)
    f.write("\n")
PY
  mv -f "$tmp_out" "$WORK/prepare.json"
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
  # Verify state-backend lookup credentials BEFORE creating any billable resources so teardown's
  # read-only precheck cannot fail later due to missing CLI/ADC/OIDC credentials.
  local pre_access
  pre_access=$(check_remote_state_exists "$WORK/prepare.json") \
    || die "state-backend lookup credentials failed before provisioning; fix backend authentication before creating billable resources"
  log "state-backend lookup verified before provision (current state: $pre_access)"
  rm -f "$WORK/provision-complete.ok"
  step plan bastion plan --env "$ENV_NAME" -o json >"$WORK/plan.json"
  step provision bastion provision --env "$ENV_NAME" --yes --non-interactive --timeout 1800 -o json >"$WORK/provision.json"
  if python3 -I -c 'import json, sys; sys.exit(0 if json.load(open(sys.argv[1])).get("status") == "succeeded" else 1)' "$WORK/provision.json" 2>/dev/null; then
    : >"$WORK/provision-complete.ok"
  fi
}

cmd_deploy() {
  check_inputs
  verify_prepare_binding
  step deploy bastion deploy --env "$ENV_NAME" --non-interactive --timeout 1800 -o json >"$WORK/deploy.json"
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
  local eff_mode="${QUAL_MODE:-teardown}"
  if [ "$eff_mode" = qualify ] && [ ! -f "$WORK/plan.json" ] && [ ! -f "$WORK/provision.json" ] && [ ! -d "$WORK/.bastion/deployments" ]; then
    log "teardown skipped: provision did not start in this run"
    return 0
  fi
  verify_prepare_binding
  if [ "$eff_mode" != qualify ]; then
    [ -n "${QUAL_EXPECTED_PREPARE_JSON:-}" ] && [ -f "$QUAL_EXPECTED_PREPARE_JSON" ] \
      || die "recovery teardown (QUAL_MODE=${QUAL_MODE:-<unset>}) requires QUAL_EXPECTED_PREPARE_JSON pointing to the original run's prepare.json artifact so the remote backend locator is verified before teardown (set QUAL_MODE=qualify only for in-run teardown)"
  fi
  if [ -n "${QUAL_EXPECTED_PREPARE_JSON:-}" ]; then
    python3 -I - "$QUAL_EXPECTED_PREPARE_JSON" "$WORK/prepare.json" <<'PY'
import json, sys
exp = json.load(open(sys.argv[1]))
got = json.load(open(sys.argv[2]))
for k in ("provider", "region", "label", "backend"):
    if exp.get(k) != got.get(k):
        sys.exit(
            f"[cloud-qualification] FAIL: teardown backend/target does not match original run's "
            f"prepare.json ({k}: expected={exp.get(k)!r}, configured={got.get(k)!r})"
        )
PY
  fi
  # Verify via a read-only provider lookup that the remote state object exists BEFORE invoking
  # `bastion destroy` or `tofu init`/`state pull` (which can create an empty remote state object
  # on Azure/GCS/S3 when pointed at an absent key).
  local pre_status
  pre_status=$(check_remote_state_exists "$WORK/prepare.json") || {
    printf 'state-empty\t2\t0\n' >>"$STEPS"
    die "teardown UNVERIFIED: could not check remote state object before teardown"
  }
  if [ "$pre_status" = absent ]; then
    printf 'state-empty\t2\t0\n' >>"$STEPS"
    die "teardown UNVERIFIED: no remote state object exists at the configured backend for $LABEL before destroy; confirm backend variables match the original run's cloud-qualification-$LABEL-prepare artifact (prepare.json) and check the cloud console for resources with $(leftovers)"
  fi
  [ "$pre_status" = present ] || {
    printf 'state-empty\t2\t0\n' >>"$STEPS"
    die "teardown UNVERIFIED: unexpected remote state lookup result: $pre_status"
  }
  local rc=0
  step destroy bastion destroy --env "$ENV_NAME" --confirm "$ENV_NAME" --delete-data --non-interactive \
    --timeout 1800 -o json >"$WORK/destroy.json" || rc=$?
  # destroy removes its rendered copy on success, so read the remote state through a fresh render.
  rm -rf "$WORK/state-check"
  bastion render --env "$ENV_NAME" --out "$WORK/state-check" >/dev/null
  local backend_tf wd status left
  backend_tf=$(find "$WORK/state-check" -path '*infrastructure/blueprints/*' -name backend.tf -print -quit)
  [ -n "$backend_tf" ] && [ -f "$backend_tf" ] || die "rendered blueprint backend.tf not found under $WORK/state-check"
  wd=$(dirname "$backend_tf")
  [ -d "$wd" ] || die "rendered blueprint directory not found under $WORK/state-check"
  # Keep raw OpenTofu state JSON in a private temporary directory OUTSIDE $WORK, scoped to a
  # subshell whose EXIT/INT/TERM traps are armed immediately so even mid-audit cancellation never
  # leaves raw resource attributes on disk.
  local audit_out="$WORK/.state-audit-result"
  rm -f "$audit_out"
  # The lock supervisor signals the whole process group but waits only for this shell. With these
  # traps set, Bash runs them after the foreground subshell has ended, so a canceled teardown never
  # returns before the raw state is deleted. Without them this shell would die at once.
  trap 'exit 130' INT
  trap 'exit 143' TERM
  (
    state_tmp=""
    child_pid=""
    # shellcheck disable=SC2329 # invoked via EXIT/INT/TERM traps below
    cleanup_state_tmp() {
      if [ -n "${child_pid:-}" ]; then
        kill -TERM "$child_pid" 2>/dev/null || true
        wait "$child_pid" 2>/dev/null || true
      fi
      [ -n "${state_tmp:-}" ] && rm -rf -- "$state_tmp"
    }
    trap cleanup_state_tmp EXIT
    trap 'cleanup_state_tmp; exit 130' INT
    trap 'cleanup_state_tmp; exit 143' TERM
    state_tmp=$(mktemp -d "${TMPDIR:-/tmp}/bastion-qual-state.XXXXXX")
    chmod 0700 "$state_tmp"

    run_audit_cmd() {
      "$@" &
      child_pid=$!
      local cmd_rc=0
      wait "$child_pid" || cmd_rc=$?
      child_pid=""
      return "$cmd_rc"
    }

    run_audit_cmd tofu_clean -chdir="$wd" init -input=false >"$WORK/state-init.log" 2>&1 \
      || die "tofu init for the state check failed (see state-init.log)"
    run_audit_cmd tofu_clean -chdir="$wd" state pull >"$state_tmp/state-pull.json" 2>"$WORK/state-pull.err" \
      || die "tofu state pull failed for the state check (see state-pull.err)"
    run_audit_cmd tofu_clean -chdir="$wd" show -json >"$state_tmp/state-after-destroy.json" 2>"$WORK/state-show.err" \
      || die "tofu show failed for the state check (see state-show.err)"
    st=$(state_status "$state_tmp/state-pull.json" "$state_tmp/state-after-destroy.json") \
      || die "cannot classify state status for the state check"
    lf=""
    if [ "$st" = non-empty ]; then
      lf=$(state_addresses "$state_tmp/state-after-destroy.json") \
        || die "cannot read the state document for the state check"
    fi
    printf '%s\n%s' "$st" "$lf" >"$audit_out"
  )
  trap - INT TERM
  status=$(sed -n '1p' "$audit_out")
  left=$(sed -n '2,$p' "$audit_out")
  rm -f "$audit_out"
  if [ "$status" = non-empty ] || [ -n "$left" ]; then
    printf '%s\n' "$left" >"$WORK/state-left.txt"
    printf 'state-empty\t1\t0\n' >>"$STEPS"
    die "managed resources remain in state after destroy (see state-left.txt); charges continue until deleted — re-run cloud-qualification with mode=teardown and run_label=$LABEL or manually remove the resources with $(leftovers) (see docs/qualification/README.md)"
  fi
  if [ "$status" = absent ]; then
    printf 'state-empty\t2\t0\n' >>"$STEPS"
    die "teardown UNVERIFIED: no remote state object exists at the configured backend for $LABEL; confirm backend variables match the original run's cloud-qualification-$LABEL-prepare artifact (prepare.json) and check the cloud console for resources with $(leftovers)"
  fi
  printf 'state-empty\t0\t0\n' >>"$STEPS"
  [ "$rc" = 0 ] || die "ferrum-bastion destroy exited $rc; verify no billable resources remain with $(leftovers) and re-run cloud-qualification with mode=teardown and run_label=$LABEL if needed (see docs/qualification/README.md)"
  if [ "$eff_mode" = qualify ] && [ -f "$WORK/provision-complete.ok" ]; then
    log "teardown complete: verified empty remote state with no managed resources left"
    return 0
  fi
  # When provisioning did not complete cleanly on this runner (failed/interrupted apply or a
  # separate recovery runner), a cloud provider may have created a resource (such as GCP regional
  # external address, which is labeled in a second request after reservation)
  # before OpenTofu recorded it in state. Tracked state is empty, but report cleanup as unverified
  # until checked in the cloud console.
  printf 'provider-audit\t2\t0\n' >>"$STEPS"
  die "teardown UNVERIFIED for pre-state resources (tracked OpenTofu state is empty, but provisioning completion is unknown on this runner): verify in the cloud console that no resources remain with $(leftovers)"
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
  prepare) with_work_lock 0 0 _prepare ;;
  provision) with_work_lock 0 0 _provision ;;
  deploy) with_work_lock 0 0 _deploy ;;
  probe) cmd_probe ;;
  teardown) validate_teardown_prelock; with_work_lock "${QUAL_TEARDOWN_LOCK_WAIT:-90}" 1 _teardown ;;
  record) cmd_record ;;
  _prepare) [ "${_QUAL_LOCKED:-0}" = 1 ] || die "internal subcommand"; cmd_prepare ;;
  _provision) [ "${_QUAL_LOCKED:-0}" = 1 ] || die "internal subcommand"; cmd_provision ;;
  _deploy) [ "${_QUAL_LOCKED:-0}" = 1 ] || die "internal subcommand"; cmd_deploy ;;
  _teardown) [ "${_QUAL_LOCKED:-0}" = 1 ] || die "internal subcommand"; cmd_teardown ;;
  # Offline helpers (no cloud access), exercised by tests/unit/qualification_helpers.sh.
  endpoints) [ "$#" -eq 2 ] || { echo "usage: $0 endpoints <outputs.json>" >&2; exit 2; }; http_endpoints "$2" ;;
  state-addresses) [ "$#" -eq 2 ] || { echo "usage: $0 state-addresses <tofu show -json file>" >&2; exit 2; }; state_addresses "$2" ;;
  state-status) [ "$#" -eq 3 ] || { echo "usage: $0 state-status <state-pull.json> <tofu-show.json>" >&2; exit 2; }; state_status "$2" "$3" ;;
  remote-state-exists) [ "$#" -eq 2 ] || { echo "usage: $0 remote-state-exists <prepare.json>" >&2; exit 2; }; check_remote_state_exists "$2" ;;
  *) echo "usage: $0 authorize|prepare|provision|probe|deploy|teardown|record" >&2; exit 2 ;;
esac
