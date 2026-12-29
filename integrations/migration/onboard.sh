#!/usr/bin/env bash
# Ferrum Bastion: migration-assisted onboarding (evaluation only).
#
#   onboard.sh --from <kong|nginx|traefik|envoy|istio> --input <file> --name <eval-name> [options]
#   onboard.sh --teardown --name <eval-name> [--workdir DIR]
#
# Eight steps, each writing into --workdir (default ./ferrum-migration-eval/<name>):
#   1 inspect      ferrum-migrate platforms + check --json (writes nothing, reads one local file)
#   2 report       ferrum-migrate convert -> migration-report.json/.md; refused/partial counts summarized
#   3 config       resources.yaml + ferrum.conf (from step 2), ferrum.env (listener-safe env),
#                  evaluation TLS material when the profile serves HTTPS (HTTPS-only routes whose source
#                  names no certificate get private evaluation paths in 03-config/ferrum.conf)
#   4 validate     ferrum-edge validate --settings ferrum.conf --spec resources.yaml inside the pinned
#                  Edge image digest (docker run --rm, read-only mounts, --network none)
#   5 evaluate     ferrum-stack.yaml (profile migration-evaluation, compose target, own project, loopback);
#                  `ferrum-bastion lock` + `deploy --env evaluation` when the CLI is on PATH and can
#                  express the settings and options, otherwise the Edge container directly in file mode
#                  on 127.0.0.1
#   6 acceptance   Anvil (integrations/anvil/run-acceptance.sh) if installed, otherwise curl route probes
#   7 cutover-plan.md   (human-approval gates; this script never changes DNS or load balancers)
#   8 rollback.md
#
# Guarantees: never touches production traffic (no DNS, load balancer or source-platform change; ports
# bind 127.0.0.1 only), never modifies the source configuration (sha256 checked before and after), never
# writes gateway resources through an admin API (ADR-0005), stops at ferrum-migrate exit 4 unless
# --accept-review-required. The official Edge image sets FERRUM_MODE=database and FERRUM_LOG_LEVEL=warn in
# its environment, which overrides ferrum.conf, so this script passes every setting of the evaluation's
# ferrum.conf as explicit container environment (03-config/ferrum.env).
#
# Exit codes: 0 done (acceptance passed) · 2 usage · 3 ferrum-migrate rejected or failed on the input
# (its own code is printed) · 4 review required (ferrum-migrate exit 4) · 5 Edge validation failed ·
# 6 evaluation deploy failed · 7 acceptance failed · 8 prerequisite missing or wrong version.
#
# See docs/migration/README.md for the full guide.
set -euo pipefail

readonly MIGRATION_VERSION="1.5.0"   # catalog/products/migration.yaml (suite 2026.12.2)
readonly EDGE_VERSION="1.5.0"        # catalog/products/edge.yaml
readonly EXIT_USAGE=2 EXIT_MIGRATE=3 EXIT_REVIEW=4 EXIT_VALIDATE=5 EXIT_DEPLOY=6 EXIT_ACCEPT=7 EXIT_PREREQ=8

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
readonly script_dir repo_root
readonly lib="$script_dir/lib/onboard_lib.py"

from="" input="" name="" workdir="" organization="local" input_format="" tls_only=0 strict=0
k8s_sd=0 traefik_assert=0 accept_review=0 deploy_via="auto" http_host_port=18080 https_host_port=18443
eval_network="" tls_cert="" tls_key="" tls_ca="" secret_env_file="" edge_image="" acceptance="auto"
ready_timeout="" probe_timeout=10 teardown_after=0 replace=0 teardown=0
mounts=()

log() { printf '[onboard] %s\n' "$*" >&2; }
step() { printf '\n[onboard] ===== step %s =====\n' "$*" >&2; }
die() { local code="$1"; shift; printf '[onboard] ERROR: %s\n' "$*" >&2; exit "$code"; }

usage() {
  sed -n '2,4p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  cat <<'EOF'
options:
  --workdir DIR                  output directory (default ./ferrum-migration-eval/<name>); must be new or empty
  --replace                      reuse an existing --workdir created by this script (previous outputs removed)
  --organization LABEL           metadata.organization in ferrum-stack.yaml (default: local)
  --input-format F               ferrum-migrate --input-format (auto|yaml|json|toml|nginx)
  --tls-only | --strict | --kubernetes-service-discovery
  --assert-traefik-input-includes-effective-controls
                                 passed to ferrum-migrate unchanged (the Traefik one is YOUR statement)
  --accept-review-required       continue after ferrum-migrate exit 4 (evaluation only; cutover stays gated)
  --deploy-via auto|bastion|container   step 5 path (default auto). --eval-network, --mount,
                                 --secret-env-file and --edge-image need the container path: auto then
                                 takes it, bastion is refused
  --http-port N / --https-port N host ports on 127.0.0.1 (default 18080 / 18443)
  --eval-network NAME            attach the evaluation container to this existing Docker network
  --tls-cert F --tls-key F [--tls-ca F]   evaluation frontend certificate (default: throwaway CA + leaf)
  --mount HOST:CONTAINER         extra read-only file for other paths ferrum.conf names (repeatable)
  --secret-env-file F            env file with secret settings the evaluation needs (mode 0600; never printed)
  --edge-image REPO@sha256:D     override the catalog image (must be digest-pinned, e.g. a mirror)
  --acceptance auto|anvil|curl   step 6 tool (default auto: anvil if installed, else curl)
  --ready-timeout S              wait for the evaluation gateway (default 90 on the container path; the
                                 ferrum-bastion path passes a given value, at least 10, as --timeout,
                                 whose default is 600)
  --probe-timeout S (default 10)
  --teardown-after               remove the evaluation container and network after step 6
  --teardown --name N            remove an evaluation environment created by this script
EOF
}

need_arg() { [ "$#" -ge 2 ] && [ -n "$2" ] || die "$EXIT_USAGE" "$1 needs a value"; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --from) need_arg "$@"; from="$2"; shift 2 ;;
    --input) need_arg "$@"; input="$2"; shift 2 ;;
    --name) need_arg "$@"; name="$2"; shift 2 ;;
    --workdir) need_arg "$@"; workdir="$2"; shift 2 ;;
    --organization) need_arg "$@"; organization="$2"; shift 2 ;;
    --input-format) need_arg "$@"; input_format="$2"; shift 2 ;;
    --tls-only) tls_only=1; shift ;;
    --strict) strict=1; shift ;;
    --kubernetes-service-discovery) k8s_sd=1; shift ;;
    --assert-traefik-input-includes-effective-controls) traefik_assert=1; shift ;;
    --accept-review-required) accept_review=1; shift ;;
    --deploy-via) need_arg "$@"; deploy_via="$2"; shift 2 ;;
    --http-port) need_arg "$@"; http_host_port="$2"; shift 2 ;;
    --https-port) need_arg "$@"; https_host_port="$2"; shift 2 ;;
    --eval-network) need_arg "$@"; eval_network="$2"; shift 2 ;;
    --tls-cert) need_arg "$@"; tls_cert="$2"; shift 2 ;;
    --tls-key) need_arg "$@"; tls_key="$2"; shift 2 ;;
    --tls-ca) need_arg "$@"; tls_ca="$2"; shift 2 ;;
    --mount) need_arg "$@"; mounts+=("$2"); shift 2 ;;
    --secret-env-file) need_arg "$@"; secret_env_file="$2"; shift 2 ;;
    --edge-image) need_arg "$@"; edge_image="$2"; shift 2 ;;
    --acceptance) need_arg "$@"; acceptance="$2"; shift 2 ;;
    --ready-timeout) need_arg "$@"; ready_timeout="$2"; shift 2 ;;
    --probe-timeout) need_arg "$@"; probe_timeout="$2"; shift 2 ;;
    --teardown-after) teardown_after=1; shift ;;
    --teardown) teardown=1; shift ;;
    --replace) replace=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "$EXIT_USAGE" "unknown argument: $1" ;;
  esac
done

# ---------------------------------------------------------------------------- validation of arguments
[[ "$name" =~ ^[a-z]([a-z0-9-]{0,22}[a-z0-9])?$ ]] \
  || die "$EXIT_USAGE" "--name must be a lowercase DNS label of at most 24 characters"
readonly project="${name}-mig-eval"          # compose project / container prefix (<= 33 chars, dnsLabel)
readonly container="${project}-edge"
readonly label_purpose="com.ferrumedge.bastion.purpose=migration-evaluation"
[ -n "$workdir" ] || workdir="./ferrum-migration-eval/$name"

is_port() { [[ "$1" =~ ^[0-9]+$ ]] && [ "$1" -ge 1024 ] && [ "$1" -le 65535 ]; }
is_uint() { [[ "$1" =~ ^[0-9]+$ ]] && [ "$1" -ge 1 ] && [ "$1" -le 3600 ]; }

recorded_workdir_project() {
  local dir=$1 rec=""
  if [ -f "$dir/.ferrum-migration-onboarding" ]; then
    rec="$(awk -F= '$1 == "project" { print $2; exit }' "$dir/.ferrum-migration-onboarding" 2>/dev/null || true)"
  fi
  if [ -z "$rec" ] && [ -f "$dir/05-evaluation/ferrum-stack.yaml" ]; then
    rec="$(awk -F': *' '/^[[:space:]]*projectName:[[:space:]]*/ { gsub(/["'\'']/, "", $2); print $2; exit }' "$dir/05-evaluation/ferrum-stack.yaml" 2>/dev/null || true)"
  fi
  printf '%s' "$rec"
}

teardown_env() {
  command -v docker >/dev/null 2>&1 || die "$EXIT_PREREQ" "docker is required"
  local wd_abs="" via="container" rec_project="" has_workdir=0
  if [ -d "$workdir" ]; then
    has_workdir=1
    wd_abs="$(cd "$workdir" && pwd)"
    rec_project="$(recorded_workdir_project "$wd_abs")"
    if [ -n "$rec_project" ] && [ "$rec_project" != "$project" ]; then
      die "$EXIT_USAGE" "$workdir belongs to evaluation project '$rec_project', not '$project'; pass matching --name or a different --workdir"
    fi
    [ -f "$wd_abs/05-evaluation/deploy-path.txt" ] && via="$(head -n1 "$wd_abs/05-evaluation/deploy-path.txt")"
  fi
  if [ "$via" = "bastion" ]; then
    # --teardown / --teardown-after is the operator's confirmation. The evaluation environment was
    # generated by this script, is never protected, and destroy acts only on managed resources.
    command -v ferrum-bastion >/dev/null 2>&1 \
      || die "$EXIT_PREREQ" "deployed with ferrum-bastion, which is not on PATH; run in $wd_abs/05-evaluation: ferrum-bastion destroy --env evaluation --confirm evaluation --delete-data"
    log "removing the ferrum-bastion evaluation in $wd_abs/05-evaluation"
    (cd "$wd_abs/05-evaluation" && ferrum-bastion destroy --env evaluation --confirm evaluation --delete-data --non-interactive) \
      >"$wd_abs/05-evaluation/destroy.log" 2>&1 \
      || { cat "$wd_abs/05-evaluation/destroy.log" >&2; die "$EXIT_DEPLOY" "ferrum-bastion destroy failed; see $wd_abs/05-evaluation/destroy.log"; }
    log "ferrum-bastion destroy: done"
    return 0
  fi
  docker_err_is_missing_object() {
    local __kind=$1 __ref=$2 __err=$3
    case "$__kind" in
      container)
        printf '%s' "$__err" | grep -Fiq "no such container: $__ref" \
          || printf '%s' "$__err" | grep -Fiq "no such object: $__ref"
        ;;
      network)
        printf '%s' "$__err" | grep -Fiq "network $__ref not found" \
          || printf '%s' "$__err" | grep -Fiq "no such network: $__ref" \
          || printf '%s' "$__err" | grep -Fiq "no such object: $__ref"
        ;;
      *) return 1 ;;
    esac
  }
  docker_inspect_or_absent() {
    local __out_var=$1 __kind=$2 __ref=$3; shift 3
    local __err_file __out='' __err='' __rc=0
    __err_file="$(mktemp)"
    __out="$(docker "$@" "$__ref" 2>"$__err_file")" || __rc=$?
    if [ "$__rc" -eq 0 ]; then
      rm -f "$__err_file"
      printf -v "$__out_var" '%s' "$__out"
      return 0
    fi
    __err="$(cat "$__err_file" 2>/dev/null || true)"
    rm -f "$__err_file"
    if docker_err_is_missing_object "$__kind" "$__ref" "$__err"; then
      printf -v "$__out_var" '%s' ""
      return 3
    fi
    die "$EXIT_DEPLOY" "docker $* $__ref failed during teardown: ${__err:-exit $__rc}"
  }
  docker_rm_container_checked() {
    local __cid=$1 __err_file __err='' __rc=0
    __err_file="$(mktemp)"
    docker rm -f "$__cid" >/dev/null 2>"$__err_file" || __rc=$?
    __err="$(cat "$__err_file" 2>/dev/null || true)"
    rm -f "$__err_file"
    if [ "$__rc" -eq 0 ]; then
      log "removed container $container ($__cid)"
      return 0
    fi
    if docker_err_is_missing_object container "$__cid" "$__err"; then
      log "container $container ($__cid) already removed"
      return 0
    fi
    die "$EXIT_DEPLOY" "failed to remove evaluation container $container ($__cid): ${__err:-exit $__rc}"
  }
  local ids="" cid="" c_meta="" rec_cid="" rec_net_id="" net_id="" net_ok="" net_info="" attached_net_ids="" inspect_rc=0
  if [ "$has_workdir" = 1 ]; then
    if [ -s "$wd_abs/05-evaluation/container.id" ]; then
      rec_cid="$(head -n1 "$wd_abs/05-evaluation/container.id")"
      inspect_rc=0
      docker_inspect_or_absent c_meta container "$rec_cid" container inspect -f '{{.Name}}|{{index .Config.Labels "com.ferrumedge.bastion.purpose"}}|{{index .Config.Labels "com.ferrumedge.bastion.stack"}}|{{index .Config.Labels "com.ferrumedge.bastion.environment"}}|{{index .Config.Labels "com.ferrumedge.bastion.ownership"}}' || inspect_rc=$?
      if [ "$inspect_rc" -eq 0 ] && [ "$c_meta" = "/${container}|migration-evaluation|${project}|evaluation|managed" ]; then
        ids="$rec_cid"
        inspect_rc=0
        docker_inspect_or_absent attached_net_ids container "$rec_cid" container inspect -f '{{range .NetworkSettings.Networks}}{{.NetworkID}}{{"\n"}}{{end}}' || inspect_rc=$?
      fi
    elif [ ! -f "$wd_abs/.ferrum-migration-onboarding" ] && [ ! -d "$wd_abs/05-evaluation" ]; then
      ids="$(docker ps -aq \
        --filter "name=^/${container}$" \
        --filter "label=$label_purpose" \
        --filter "label=com.ferrumedge.bastion.stack=$project" \
        --filter "label=com.ferrumedge.bastion.environment=evaluation" \
        --filter "label=com.ferrumedge.bastion.ownership=managed")"
    fi
  else
    ids="$(docker ps -aq \
      --filter "name=^/${container}$" \
      --filter "label=$label_purpose" \
      --filter "label=com.ferrumedge.bastion.stack=$project" \
      --filter "label=com.ferrumedge.bastion.environment=evaluation" \
      --filter "label=com.ferrumedge.bastion.ownership=managed")"
  fi
  if [ "$has_workdir" = 1 ] && [ ! -s "$wd_abs/05-evaluation/network.id" ] && [ -n "$attached_net_ids" ]; then
    while IFS= read -r net_id; do
      [ -n "$net_id" ] || continue
      inspect_rc=0
      docker_inspect_or_absent net_info network "$net_id" network inspect -f '{{.Name}}|{{index .Labels "com.ferrumedge.bastion.purpose"}}|{{index .Labels "com.ferrumedge.bastion.stack"}}|{{index .Labels "com.ferrumedge.bastion.environment"}}|{{index .Labels "com.ferrumedge.bastion.ownership"}}' || inspect_rc=$?
      if [ "$inspect_rc" -eq 0 ] && [ "$net_info" = "${project}-net|migration-evaluation|${project}|evaluation|managed" ]; then
        mkdir -p "$wd_abs/05-evaluation"
        printf '%s\n' "$net_id" >"$wd_abs/05-evaluation/network.id"
        break
      fi
    done <<<"$attached_net_ids"
  fi
  if [ -n "$ids" ]; then
    while IFS= read -r cid; do
      [ -n "$cid" ] || continue
      [ -n "$wd_abs" ] && [ -d "$wd_abs/05-evaluation" ] && docker logs "$cid" >"$wd_abs/05-evaluation/edge.log" 2>&1 || true
      docker_rm_container_checked "$cid"
    done <<<"$ids"
  else
    log "no owned container $container recorded for this evaluation"
  fi
  if [ "$has_workdir" = 1 ]; then
    if [ -s "$wd_abs/05-evaluation/network.id" ]; then
      rec_net_id="$(head -n1 "$wd_abs/05-evaluation/network.id")"
      inspect_rc=0
      docker_inspect_or_absent net_ok network "$rec_net_id" network inspect -f '{{index .Labels "com.ferrumedge.bastion.purpose"}}|{{index .Labels "com.ferrumedge.bastion.stack"}}|{{index .Labels "com.ferrumedge.bastion.environment"}}|{{index .Labels "com.ferrumedge.bastion.ownership"}}' || inspect_rc=$?
      if [ "$inspect_rc" -eq 0 ] && [ "$net_ok" = "migration-evaluation|${project}|evaluation|managed" ]; then
        if docker network rm "$rec_net_id" >/dev/null; then
          log "removed network ${project}-net ($rec_net_id)"
        else
          die "$EXIT_DEPLOY" "failed to remove network ${project}-net ($rec_net_id); detach any attached containers and re-run --teardown"
        fi
      fi
    else
      inspect_rc=0
      docker_inspect_or_absent net_id network "${project}-net" network inspect -f '{{.Id}}' || inspect_rc=$?
      if [ "$inspect_rc" -eq 0 ] && [ -n "$net_id" ]; then
        inspect_rc=0
        docker_inspect_or_absent net_ok network "$net_id" network inspect -f '{{index .Labels "com.ferrumedge.bastion.purpose"}}|{{index .Labels "com.ferrumedge.bastion.stack"}}|{{index .Labels "com.ferrumedge.bastion.environment"}}|{{index .Labels "com.ferrumedge.bastion.ownership"}}' || inspect_rc=$?
        if [ "$inspect_rc" -eq 0 ] && [ "$net_ok" = "migration-evaluation|${project}|evaluation|managed" ]; then
          log "warning: leaving legacy network ${project}-net ($net_id) because $wd_abs has no recorded network.id or container attachment; remove manually if unused"
        fi
      fi
    fi
  else
    inspect_rc=0
    docker_inspect_or_absent net_id network "${project}-net" network inspect -f '{{.Id}}' || inspect_rc=$?
    if [ "$inspect_rc" -eq 0 ] && [ -n "$net_id" ]; then
      inspect_rc=0
      docker_inspect_or_absent net_ok network "$net_id" network inspect -f '{{index .Labels "com.ferrumedge.bastion.purpose"}}|{{index .Labels "com.ferrumedge.bastion.stack"}}|{{index .Labels "com.ferrumedge.bastion.environment"}}|{{index .Labels "com.ferrumedge.bastion.ownership"}}' || inspect_rc=$?
      if [ "$inspect_rc" -eq 0 ] && [ "$net_ok" = "migration-evaluation|${project}|evaluation|managed" ]; then
        if docker network rm "$net_id" >/dev/null; then
          log "removed network ${project}-net ($net_id)"
        else
          die "$EXIT_DEPLOY" "failed to remove network ${project}-net ($net_id); detach any attached containers and re-run --teardown"
        fi
      fi
    fi
  fi
}

if [ "$teardown" = 1 ]; then
  teardown_env
  exit 0
fi

case "$from" in kong|nginx|traefik|envoy|istio) ;; *) die "$EXIT_USAGE" "--from must be kong, nginx, traefik, envoy or istio" ;; esac
[ -n "$input" ] || die "$EXIT_USAGE" "--input is required"
case "$deploy_via" in auto|bastion|container) ;; *) die "$EXIT_USAGE" "--deploy-via must be auto, bastion or container" ;; esac
case "$acceptance" in auto|anvil|curl) ;; *) die "$EXIT_USAGE" "--acceptance must be auto, anvil or curl" ;; esac
is_port "$http_host_port" || die "$EXIT_USAGE" "--http-port must be 1024-65535"
is_port "$https_host_port" || die "$EXIT_USAGE" "--https-port must be 1024-65535"
[ -z "$ready_timeout" ] || is_uint "$ready_timeout" || die "$EXIT_USAGE" "--ready-timeout must be 1-3600"
is_uint "$probe_timeout" || die "$EXIT_USAGE" "--probe-timeout must be 1-3600"
# Bash arithmetic reads a leading zero as octal.
[ -z "$ready_timeout" ] || ready_timeout=$((10#$ready_timeout))
[[ "$organization" =~ ^[a-z]([a-z0-9-]{0,38}[a-z0-9])?$ ]] || die "$EXIT_USAGE" "--organization must be a DNS label"
if [ -n "$tls_cert$tls_key" ] && { [ -z "$tls_cert" ] || [ -z "$tls_key" ]; }; then
  die "$EXIT_USAGE" "--tls-cert and --tls-key go together"
fi
for m in "${mounts[@]+"${mounts[@]}"}"; do
  [[ "$m" == /*:/* ]] || die "$EXIT_USAGE" "--mount takes ABSOLUTE_HOST_PATH:ABSOLUTE_CONTAINER_PATH"
  [ -f "${m%%:*}" ] || die "$EXIT_USAGE" "--mount source is not a file: ${m%%:*}"
done
if [ -n "$secret_env_file" ]; then
  [ -f "$secret_env_file" ] || die "$EXIT_USAGE" "--secret-env-file not found"
  loose="$(find "$secret_env_file" \( -perm -040 -o -perm -020 -o -perm -010 -o -perm -004 -o -perm -002 -o -perm -001 \) -print)"
  [ -z "$loose" ] || die "$EXIT_USAGE" "--secret-env-file must not be group/world accessible (chmod 600)"
fi
if [ -n "$edge_image" ]; then
  [[ "$edge_image" =~ ^[^[:space:]@]+@sha256:[0-9a-f]{64}$ ]] || die "$EXIT_USAGE" "--edge-image must be REPO@sha256:<64 hex>"
fi
# Options given that ferrum-stack.yaml and `ferrum-bastion deploy` cannot carry. Step 4 validates with
# them, so step 5 must not deploy without them.
container_only=()
[ -z "$eval_network" ] || container_only+=("--eval-network")
[ -z "$edge_image" ] || container_only+=("--edge-image")
[ "${#mounts[@]}" -eq 0 ] || container_only+=("--mount")
[ -z "$secret_env_file" ] || container_only+=("--secret-env-file")
bastion_timeout=()
if [ -n "$ready_timeout" ]; then
  # 10 seconds is the least `ferrum-bastion --timeout` accepts.
  if [ "$ready_timeout" -ge 10 ]; then
    bastion_timeout=(--timeout "$ready_timeout")
  else
    container_only+=("--ready-timeout $ready_timeout")
  fi
fi
ready_timeout="${ready_timeout:-90}"
if [ "$deploy_via" = bastion ] && [ "${#container_only[@]}" -gt 0 ]; then
  die "$EXIT_USAGE" "--deploy-via bastion cannot apply ${container_only[*]}; leave them out, or use --deploy-via auto or container"
fi

# ---------------------------------------------------------------------------- prerequisites
command -v docker >/dev/null 2>&1 || die "$EXIT_PREREQ" "docker is required (steps 4-5 run the pinned Edge image)"
docker info >/dev/null 2>&1 || die "$EXIT_PREREQ" "the Docker daemon is not reachable"
command -v openssl >/dev/null 2>&1 || die "$EXIT_PREREQ" "openssl is required"
command -v curl >/dev/null 2>&1 || die "$EXIT_PREREQ" "curl is required"
migrate="${FERRUM_MIGRATE:-$(command -v ferrum-migrate || true)}"
[ -n "$migrate" ] && [ -x "$migrate" ] \
  || die "$EXIT_PREREQ" "ferrum-migrate not found (python -m pip install ferrum-migration==$MIGRATION_VERSION, or set FERRUM_MIGRATE)"
migrate_version="$("$migrate" --version 2>/dev/null | awk '{print $2}')"
[ "$migrate_version" = "$MIGRATION_VERSION" ] \
  || die "$EXIT_PREREQ" "ferrum-migrate $migrate_version is not the suite version $MIGRATION_VERSION (catalog/products/migration.yaml)"

# An interpreter with PyYAML for the helper: FERRUM_MIGRATE_PYTHON, the one ferrum-migrate runs on, python3.
find_python() {
  local shebang interp cand
  shebang="$(head -n1 "$migrate" 2>/dev/null || true)"
  interp=""
  if [[ "$shebang" == '#!'* ]]; then
    read -r -a parts <<<"${shebang#\#!}"
    interp="${parts[0]:-}"
    [[ "$interp" == */env ]] && interp="$(command -v "${parts[1]:-python3}" || true)"
  fi
  for cand in "${FERRUM_MIGRATE_PYTHON:-}" "$interp" "$(command -v python3 || true)"; do
    [ -n "$cand" ] && [ -x "$cand" ] && "$cand" -I -c 'import yaml' >/dev/null 2>&1 && { printf '%s\n' "$cand"; return 0; }
  done
  return 1
}
py="$(find_python)" || die "$EXIT_PREREQ" "no Python with PyYAML found (set FERRUM_MIGRATE_PYTHON)"
pylib() { "$py" -I "$lib" "$@"; }

[ -n "$edge_image" ] || edge_image="$(pylib catalog-image "$repo_root/catalog/products/edge.yaml" "$EDGE_VERSION")"

# ---------------------------------------------------------------------------- work directory
if [ -e "$workdir" ]; then
  if [ -n "$(ls -A "$workdir" 2>/dev/null)" ]; then
    [ "$replace" = 1 ] || die "$EXIT_USAGE" "$workdir is not empty (use --replace to reuse it, or pick a new --workdir)"
    [ -f "$workdir/.ferrum-migration-onboarding" ] || die "$EXIT_USAGE" "$workdir was not created by onboard.sh; refusing --replace"
    wd_check="$(cd "$workdir" && pwd)"
    rec_project="$(recorded_workdir_project "$wd_check")"
    if [ -n "$rec_project" ] && [ "$rec_project" != "$project" ]; then
      die "$EXIT_USAGE" "$workdir belongs to evaluation project '$rec_project', not '$project'; refusing --replace"
    fi
    teardown_env
    rm -rf "${workdir:?}/01-inspect" "${workdir:?}/02-convert" "${workdir:?}/03-config" "${workdir:?}/04-validate" \
      "${workdir:?}/05-evaluation" "${workdir:?}/06-acceptance"
    rm -f "${workdir:?}/cutover-plan.md" "${workdir:?}/rollback.md" "${workdir:?}/onboarding-summary.md"
  fi
fi
mkdir -p "$workdir"
chmod 0700 "$workdir"
wd="$(cd "$workdir" && pwd)"
readonly wd
printf 'project=%s\n' "$project" >"$wd/.ferrum-migration-onboarding"
summary="$wd/onboarding-summary.md"
{
  echo "# Migration onboarding summary: $name"
  echo
  echo "Source platform: \`$from\` · ferrum-migrate $migrate_version · Edge image \`$edge_image\`"
  echo
} >"$summary"
record() { printf '%s\n' "$*" >>"$summary"; }

# ---------------------------------------------------------------------------- step 1: inspect
step "1/8 inspect the source configuration (read-only)"
[ -f "$input" ] && [ ! -L "$input" ] || die "$EXIT_USAGE" "--input must be one regular local file (not a directory or symlink)"
input_abs="$(cd "$(dirname "$input")" && pwd)/$(basename "$input")"
input_sha_before="$(pylib sha256 "$input_abs")"
mkdir -p "$wd/01-inspect"
"$migrate" platforms >"$wd/01-inspect/platforms.txt"
grep -q "^$from " "$wd/01-inspect/platforms.txt" || die "$EXIT_MIGRATE" "ferrum-migrate $migrate_version does not list platform $from"

mig_opts=(--from "$from")
[ -n "$input_format" ] && mig_opts+=(--input-format "$input_format")
[ "$tls_only" = 1 ] && mig_opts+=(--tls-only)
[ "$strict" = 1 ] && mig_opts+=(--strict)
[ "$k8s_sd" = 1 ] && mig_opts+=(--kubernetes-service-discovery)
[ "$traefik_assert" = 1 ] && mig_opts+=(--assert-traefik-input-includes-effective-controls)
# run mode is always file: the evaluation runs Ferrum Edge in file mode (ferrum-migrate default).
mig_opts+=(--run-mode file)

set +e
"$migrate" check "$input_abs" "${mig_opts[@]}" --json >"$wd/01-inspect/check-report.json" 2>"$wd/01-inspect/check.stderr"
check_rc=$?
set -e
log "ferrum-migrate check exit $check_rc (0 converted, 4 review required, 3 input rejected)"
{
  echo "## 1. Inspect"
  echo
  echo "- Input: \`$input_abs\` ($(wc -c <"$input_abs" | tr -d ' ') bytes, sha256 \`$input_sha_before\`), read only."
  echo "- \`ferrum-migrate platforms\` lists \`$from\`; \`ferrum-migrate check --json\` exit $check_rc."
  echo
} >>"$summary"
case "$check_rc" in
  0|4) ;;
  *) cat "$wd/01-inspect/check.stderr" >&2 || true
     die "$EXIT_MIGRATE" "ferrum-migrate check exited $check_rc (1 internal, 2 usage, 3 input rejected); nothing converted" ;;
esac

# ---------------------------------------------------------------------------- step 2: report
step "2/8 compatibility report (ferrum-migrate convert)"
out="$wd/02-convert"
set +e
"$migrate" convert "$input_abs" "${mig_opts[@]}" --out "$out" >"$wd/01-inspect/convert.stdout" 2>"$wd/01-inspect/convert.stderr"
convert_rc=$?
set -e
case "$convert_rc" in
  0|4) ;;
  *) cat "$wd/01-inspect/convert.stderr" >&2 || true
     die "$EXIT_MIGRATE" "ferrum-migrate convert exited $convert_rc (1 internal, 2 usage, 3 input rejected, 5 output unsafe)" ;;
esac
pylib report-summary "$out/migration-report.json" >"$out/summary.txt"
cat "$out/summary.txt" >&2
refused="$(sed -n 's/^refused_routes=//p' "$out/summary.txt")"
placeholders="$(sed -n 's/^fail_closed_placeholders=//p' "$out/summary.txt")"
errors="$(sed -n 's/^caveats_error=\([0-9]*\).*/\1/p' "$out/summary.txt")"
{
  echo "## 2. Compatibility report"
  echo
  echo "\`ferrum-migrate convert\` exit **$convert_rc**. Refused routes: **$refused**; fail-closed placeholders"
  echo "(partial): **$placeholders**; error caveats: **$errors**. Full report: \`02-convert/migration-report.md\`."
  echo
  echo '```'
  cat "$out/summary.txt"
  echo '```'
  echo
} >>"$summary"
if [ "$convert_rc" = 4 ] && [ "$accept_review" != 1 ]; then
  record "**Stopped: review required (exit 4).** Read \`02-convert/migration-report.md\`, then re-run with"
  record "\`--accept-review-required\` to evaluate anyway. Cutover stays gated on resolving every error."
  log "ferrum-migrate exit 4: review required. Stopping (re-run with --accept-review-required to evaluate anyway)."
  exit "$EXIT_REVIEW"
fi
[ "$convert_rc" = 4 ] && record "Operator accepted review-required output **for evaluation only** (\`--accept-review-required\`)." && record ""

# ---------------------------------------------------------------------------- step 3: config
step "3/8 Ferrum configuration (resources.yaml + ferrum.conf)"
cfg="$wd/03-config"
mkdir -p "$cfg"
[ -f "$out/resources.yaml" ] && [ -f "$out/ferrum.conf" ] || die "$EXIT_MIGRATE" "convert did not write resources.yaml and ferrum.conf"
# The ferrum.conf the evaluation validates and runs: the converted one, plus private evaluation
# certificate paths when the routes are HTTPS-only and the source names no certificate.
conf="$cfg/ferrum.conf"
eval_tls_paths="$(pylib eval-conf "$out/ferrum.conf" "$out/migration-report.json" "$conf")" \
  || die "$EXIT_MIGRATE" "ferrum.conf cannot be used for the evaluation (see above)"
pylib env-file "$conf" "$cfg/ferrum.env" || die "$EXIT_MIGRATE" "ferrum.conf cannot be applied as environment (see above)"
pylib listeners "$conf" >"$cfg/listeners.txt"
lval() { sed -n "s/^$1=//p" "$cfg/listeners.txt"; }
http_enabled="$(lval http_enabled)"; http_port="$(lval http_port)"
https_enabled="$(lval https_enabled)"; https_port="$(lval https_port)"
cert_cpath="$(lval cert_container_path)"; key_cpath="$(lval key_container_path)"
other_paths="$(lval other_path_settings)"
pylib routes "$out/resources.yaml" >"$cfg/routes.list"
tls_args=()
if [ "$https_enabled" = true ]; then
  mkdir -p "$cfg/tls"
  if [ -n "$tls_cert" ]; then
    cp "$tls_cert" "$cfg/tls/eval.crt"; cp "$tls_key" "$cfg/tls/eval.key"
    if [ -n "$tls_ca" ]; then cp "$tls_ca" "$cfg/tls/eval-ca.crt"; else cp "$tls_cert" "$cfg/tls/eval-ca.crt"; fi
    tls_origin="operator-supplied (--tls-cert)"
  else
    # Throwaway evaluation CA + leaf (RSA 2048, SHA-256; LibreSSL/OpenSSL defaults are not relied on).
    # Never the production key: ferrum-migrate never reads key files and neither does this script.
    san="DNS:localhost,IP:127.0.0.1"
    while IFS= read -r h; do [ -n "$h" ] && san="$san,DNS:$h"; done < <(pylib san-hosts "$out/resources.yaml")
    (
      cd "$cfg/tls"
      umask 077
      openssl req -x509 -new -newkey rsa:2048 -nodes -sha256 -days 7 -keyout eval-ca.key -out eval-ca.crt \
        -subj "/CN=Ferrum migration evaluation CA ($name)" >/dev/null 2>&1
      openssl req -new -newkey rsa:2048 -nodes -sha256 -keyout eval.key -out eval.csr \
        -subj "/CN=ferrum-migration-evaluation" >/dev/null 2>&1
      printf 'basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=%s\n' \
        "$san" >eval.ext
      openssl x509 -req -in eval.csr -CA eval-ca.crt -CAkey eval-ca.key -CAcreateserial -sha256 -days 7 \
        -extfile eval.ext -out eval.crt >/dev/null 2>&1
      rm -f eval.csr eval-ca.srl eval-ca.key
      chmod 0644 eval.crt eval-ca.crt
    ) || die "$EXIT_PREREQ" "openssl could not create the evaluation certificate"
    tls_origin="generated throwaway CA + leaf, valid 7 days, SAN $san"
  fi
  chmod 0600 "$cfg/tls/eval.key"
  # Mounted at exactly the paths ferrum.conf names, so no setting is changed for the evaluation.
  tls_args=(-v "$cfg/tls/eval.crt:$cert_cpath:ro" -v "$cfg/tls/eval.key:$key_cpath:ro")
fi
mount_args=()
for m in "${mounts[@]+"${mounts[@]}"}"; do mount_args+=(-v "$m:ro"); done
secret_args=()
[ -n "$secret_env_file" ] && secret_args=(--env-file "$secret_env_file")
{
  echo "## 3. Ferrum configuration"
  echo
  echo "- \`02-convert/resources.yaml\` sha256 \`$(pylib sha256 "$out/resources.yaml")\`; \`02-convert/ferrum.conf\` sha256 \`$(pylib sha256 "$out/ferrum.conf")\`."
  [ "$eval_tls_paths" = "evaluation_tls_paths=added" ] && echo "- The routes are HTTPS-only and the source names no certificate: \`03-config/ferrum.conf\` (the copy the evaluation validates and runs) adds \`FERRUM_FRONTEND_TLS_CERT_PATH=/cfg/eval.crt\` and \`FERRUM_FRONTEND_TLS_KEY_PATH=/cfg/eval.key\` for the evaluation certificate. Cutover needs the real certificate paths."
  echo "- Listeners after applying ferrum.conf as environment: HTTP $([ "$http_enabled" = true ] && echo "on container port $http_port" || echo "DISABLED (FERRUM_PROXY_HTTP_PORT=0)"); HTTPS $([ "$https_enabled" = true ] && echo "on container port $https_port" || echo "off")."
  echo "- \`03-config/ferrum.env\` carries every ferrum.conf setting as container environment, which takes precedence over ferrum.conf."
  [ "$https_enabled" = true ] && echo "- Evaluation TLS: $tls_origin, mounted at the certificate paths ferrum.conf names. Cutover needs the real certificate."
  [ -n "$other_paths" ] && echo "- ferrum.conf also names files for: $other_paths (provide them with --mount)."
  echo
} >>"$summary"

# ---------------------------------------------------------------------------- step 4: validate
step "4/8 validate with ferrum-edge validate in the pinned Edge image"
mkdir -p "$wd/04-validate"
uidgid="$(id -u):$(id -g)"
set +e
docker run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges --user "$uidgid" \
  --env-file "$cfg/ferrum.env" "${secret_args[@]+"${secret_args[@]}"}" \
  -v "$out/resources.yaml:/cfg/resources.yaml:ro" -v "$conf:/cfg/ferrum.conf:ro" \
  "${tls_args[@]+"${tls_args[@]}"}" "${mount_args[@]+"${mount_args[@]}"}" \
  "$edge_image" validate --settings /cfg/ferrum.conf --spec /cfg/resources.yaml >"$wd/04-validate/validate.log" 2>&1
validate_rc=$?
set -e
cat "$wd/04-validate/validate.log" >&2
{
  echo "## 4. Validate"
  echo
  echo "\`docker run --rm --network none --read-only --env-file 03-config/ferrum.env ... $edge_image validate --settings /cfg/ferrum.conf --spec /cfg/resources.yaml\`: exit **$validate_rc** (log \`04-validate/validate.log\`)."
  echo
} >>"$summary"
[ "$validate_rc" = 0 ] || die "$EXIT_VALIDATE" "ferrum-edge validate failed (exit $validate_rc); see $wd/04-validate/validate.log"

# ---------------------------------------------------------------------------- step 5: evaluation env
step "5/8 isolated evaluation environment (loopback only)"
ev="$wd/05-evaluation"
mkdir -p "$ev/migration"
cp "$out/resources.yaml" "$ev/migration/resources.yaml"
cp "$conf" "$ev/migration/ferrum.conf"
if [ "$https_enabled" = true ]; then mkdir -p "$ev/tls"; cp "$cfg/tls/eval.crt" "$cfg/tls/eval.key" "$cfg/tls/eval-ca.crt" "$ev/tls/"; fi
stack_http=0; stack_https=0
[ "$http_enabled" = true ] && stack_http="$http_host_port"
[ "$https_enabled" = true ] && stack_https="$https_host_port"
pylib stack "$ev/ferrum-stack.yaml" "$project" "$organization" "$conf" "$from" \
  "$stack_http" "$stack_https" "$([ "$https_enabled" = true ] && echo https || echo http)" \
  "${container_only[@]+"${container_only[@]}"}"
pylib expressible "$conf" "${container_only[@]+"${container_only[@]}"}" >"$ev/expressible.txt"
expressible="$(head -n1 "$ev/expressible.txt")"
via="container"
if [ "$deploy_via" != container ] && command -v ferrum-bastion >/dev/null 2>&1; then
  if [ "$expressible" = yes ]; then
    via="bastion"
  elif [ "$deploy_via" = bastion ]; then
    tail -n +2 "$ev/expressible.txt" >&2
    die "$EXIT_DEPLOY" "--deploy-via bastion: ferrum-stack.yaml cannot reproduce these ferrum.conf settings exactly (listed above)"
  fi
elif [ "$deploy_via" = bastion ]; then
  die "$EXIT_DEPLOY" "--deploy-via bastion but ferrum-bastion is not on PATH"
fi
{
  echo "$via"
  if [ "$via" = container ]; then
    if command -v ferrum-bastion >/dev/null 2>&1; then
      echo "ferrum-bastion is on PATH but the stack cannot express these settings or options exactly:"
      tail -n +2 "$ev/expressible.txt"
    else
      echo "ferrum-bastion is not on PATH."
    fi
  fi
} >"$ev/deploy-path.txt"

base_url="" ca_file="" curl_tls=()
if [ "$https_enabled" = true ]; then
  base_url="https://localhost:$https_host_port"; ca_file="$cfg/tls/eval-ca.crt"; curl_tls=(--cacert "$ca_file")
elif [ "$http_enabled" = true ]; then
  base_url="http://127.0.0.1:$http_host_port"
else
  die "$EXIT_DEPLOY" "ferrum.conf enables no proxy listener; nothing to evaluate"
fi

if [ "$via" = bastion ]; then
  log "deploying with ferrum-bastion (lock, deploy --env evaluation) in $ev"
  (cd "$ev" && ferrum-bastion lock && ferrum-bastion deploy --env evaluation --non-interactive "${bastion_timeout[@]+"${bastion_timeout[@]}"}") >"$ev/bastion.log" 2>&1 \
    || { cat "$ev/bastion.log" >&2; die "$EXIT_DEPLOY" "ferrum-bastion deploy failed; see $ev/bastion.log"; }
  ready_cmd=()
else
  net="$eval_network"
  if [ -z "$net" ]; then
    net="${project}-net"
    if existing_net_id="$(docker network inspect -f '{{.Id}}' "$net" 2>/dev/null)" && [ -n "$existing_net_id" ]; then
      existing_net_ok="$(docker network inspect -f '{{index .Labels "com.ferrumedge.bastion.purpose"}}|{{index .Labels "com.ferrumedge.bastion.stack"}}|{{index .Labels "com.ferrumedge.bastion.environment"}}|{{index .Labels "com.ferrumedge.bastion.ownership"}}' "$existing_net_id" 2>/dev/null || true)"
      [ "$existing_net_ok" = "migration-evaluation|${project}|evaluation|managed" ] \
        || die "$EXIT_DEPLOY" "Docker network $net already exists and is not owned by migration evaluation $project; use --eval-network or another --name"
      printf '%s\n' "$existing_net_id" >"$ev/network.id"
    else
      docker network create --driver bridge --label "$label_purpose" \
        --label "com.ferrumedge.bastion.stack=$project" --label "com.ferrumedge.bastion.environment=evaluation" \
        --label "com.ferrumedge.bastion.ownership=managed" "$net" >"$ev/network.id"
    fi
  else
    docker network inspect "$eval_network" >/dev/null 2>&1 || die "$EXIT_DEPLOY" "--eval-network $eval_network does not exist"
  fi
  port_args=()
  [ "$http_enabled" = true ] && port_args+=(-p "127.0.0.1:$http_host_port:$http_port")
  [ "$https_enabled" = true ] && port_args+=(-p "127.0.0.1:$https_host_port:$https_port")
  ev_tls_args=()
  [ "$https_enabled" = true ] && ev_tls_args=(-v "$ev/tls/eval.crt:$cert_cpath:ro" -v "$ev/tls/eval.key:$key_cpath:ro")
  set +e
  docker run -d --name "$container" --network "$net" \
    --label "$label_purpose" --label "com.ferrumedge.bastion.stack=$project" \
    --label "com.ferrumedge.bastion.environment=evaluation" --label "com.ferrumedge.bastion.ownership=managed" \
    --read-only --tmpfs /tmp:rw,noexec,nosuid,size=16m --cap-drop ALL --security-opt no-new-privileges \
    --pids-limit 1024 --memory 1g --user "$uidgid" \
    --env-file "$cfg/ferrum.env" "${secret_args[@]+"${secret_args[@]}"}" \
    "${port_args[@]}" \
    -v "$ev/migration/resources.yaml:/cfg/resources.yaml:ro" -v "$ev/migration/ferrum.conf:/cfg/ferrum.conf:ro" \
    "${ev_tls_args[@]+"${ev_tls_args[@]}"}" "${mount_args[@]+"${mount_args[@]}"}" \
    "$edge_image" run --settings /cfg/ferrum.conf --spec /cfg/resources.yaml >"$ev/container.id" 2>"$ev/docker-run.stderr"
  run_rc=$?
  set -e
  [ "$run_rc" = 0 ] || { cat "$ev/docker-run.stderr" >&2; die "$EXIT_DEPLOY" "docker run failed (port or container name $container in use? see $ev/docker-run.stderr)"; }
  ready_cmd=(docker exec "$container" /app/ferrum-edge health)
fi

# Readiness: Edge's own probe against its admin listener (loopback inside the container).
ready=0
if [ "${#ready_cmd[@]}" -gt 0 ]; then
  deadline=$(( $(date +%s) + ready_timeout ))
  while [ "$(date +%s)" -lt "$deadline" ]; do
    if [ "$(docker inspect -f '{{.State.Running}}' "$container" 2>/dev/null)" != true ]; then
      docker logs "$container" >"$ev/edge.log" 2>&1 || true
      die "$EXIT_DEPLOY" "the evaluation container exited; see $ev/edge.log"
    fi
    if "${ready_cmd[@]}" >/dev/null 2>&1; then ready=1; break; fi
    sleep 2
  done
  [ "$ready" = 1 ] || { docker logs "$container" >"$ev/edge.log" 2>&1 || true; die "$EXIT_DEPLOY" "Edge did not report ready within ${ready_timeout}s; see $ev/edge.log"; }
else
  ready=1  # ferrum-bastion deploy is health-gated (render contract section 2: Edge `ferrum-edge health`).
fi
{
  echo "## 5. Evaluation environment"
  echo
  echo "- \`05-evaluation/ferrum-stack.yaml\`: profile \`migration-evaluation\`, compose target, project \`$project\`, bind 127.0.0.1."
  echo "- Deployed via **$via** ($(tail -n +2 "$ev/deploy-path.txt" | tr '\n' ' '))."
  [ "$via" = container ] && echo "- Container \`$container\` on network \`$net\`, read-only root, all capabilities dropped, ports: ${port_args[*]}; ready (\`ferrum-edge health\`)."
  echo "- Gateway base URL for tests: \`$base_url\`."
  echo
} >>"$summary"

# ---------------------------------------------------------------------------- step 6: acceptance
step "6/8 acceptance tests"
acc="$wd/06-acceptance"
mkdir -p "$acc"
anvil_bin="${ANVIL_BIN:-$(command -v anvil || true)}"
tool="curl"
if [ "$acceptance" = anvil ] || { [ "$acceptance" = auto ] && [ -n "$anvil_bin" ]; }; then
  [ -n "$anvil_bin" ] || die "$EXIT_ACCEPT" "--acceptance anvil but anvil is not installed (integrations/anvil/INSTALL.md)"
  tool="anvil"
fi
host_port="$http_host_port"; scheme=http
[ "$https_enabled" = true ] && { host_port="$https_host_port"; scheme=https; }

probe() {  # probe <host> <path> -> prints "<code>\t<curl exit>\t<x-gateway-error>"
  local host="$1" path="$2" hdr code gwerr target crc=0
  hdr="$(mktemp)"
  if [ "$scheme" = https ]; then
    target="localhost"; [ -n "$host" ] && target="$host"
    code="$(curl -q -sS -o /dev/null -D "$hdr" -w '%{http_code}' --max-time "$probe_timeout" --noproxy '*' --path-as-is \
      "${curl_tls[@]}" --resolve "$target:$host_port:127.0.0.1" "https://$target:$host_port$path" 2>/dev/null)" || crc=$?
  else
    local hargs=()
    [ -n "$host" ] && hargs=(-H "Host: $host")
    code="$(curl -q -sS -o /dev/null -D "$hdr" -w '%{http_code}' --max-time "$probe_timeout" --noproxy '*' --path-as-is \
      "${hargs[@]+"${hargs[@]}"}" "http://127.0.0.1:$host_port$path" 2>/dev/null)" || crc=$?
  fi
  gwerr="$(tr -d '\r' <"$hdr" | sed -n 's/^[Xx]-[Gg]ateway-[Ee]rror: *//p' | tail -n1)"
  rm -f "$hdr"
  # curl prints the status even when the transfer then fails (truncated body, timeout): keep its exit code.
  printf '%s\t%s\t%s\n' "${code:-000}" "$crc" "${gwerr:-}"
}

pass=0 fail=0 skipped=0
us="$(printf '\037')"   # field separator of routes.tsv (see onboard_lib.py routes_tsv)
results="$acc/results.tsv"
printf 'route\tstatus\tkind\tprobe\texpect\tresult\thttp\tx-gateway-error\tnote\n' >"$results"
anvil_rc="" anvil_n=0
suite_ids="$acc/anvil-suite.routes"      # route ids the generated Anvil suite carries, one per line
anvil_codes="$acc/anvil-results.tsv"     # route id -> HTTP status taken from the Anvil report
: >"$suite_ids"; : >"$anvil_codes"
if [ "$tool" = anvil ]; then
  # The suite carries only routes it can express unambiguously (onboard_lib.py anvil_suite_routes):
  # refused placeholders (exactly 503) and routes sharing a path with another route are probed per
  # route with curl below, and every route in the suite must have its own result in the Anvil report.
  pylib openapi "$out/resources.yaml" "$acc/migrated-routes.openapi.yaml" "$suite_ids"
  anvil_n="$(grep -c . "$suite_ids" || true)"
fi
if [ "$anvil_n" -gt 0 ]; then
  log "Anvil: integrations/anvil/run-acceptance.sh with BASTION_ANVIL_OPENAPI for $anvil_n route(s) (fail-on transport; 5xx checked from the JSON report)"
  set +e
  ANVIL_BIN="$anvil_bin" BASTION_ANVIL_OPENAPI="$acc/migrated-routes.openapi.yaml" BASTION_ANVIL_FAIL_ON=transport \
    BASTION_ANVIL_CA_FILE="${ca_file:-}" \
    "$repo_root/integrations/anvil/run-acceptance.sh" --base-url "$base_url" --report-dir "$acc/anvil" >"$acc/anvil.stdout" 2>&1
  anvil_rc=$?
  set -e
  log "run-acceptance.sh exit $anvil_rc"
  if [ -f "$acc/anvil/proxy-acceptance.json" ]; then
    pylib anvil-results "$acc/anvil/proxy-acceptance.json" "$suite_ids" >"$anvil_codes" || : >"$anvil_codes"
  fi
  [ "$anvil_rc" = 0 ] || fail=$((fail + 1))
elif [ "$tool" = anvil ]; then
  log "the generated Anvil suite has no request (only refused placeholders, shared paths or skipped routes); not running Anvil"
fi
if [ "$tool" = anvil ]; then
  log "curl route probes for every route outside the Anvil suite: one GET per route through $base_url"
else
  log "curl route probes (Anvil not installed or --acceptance curl): one GET per route through $base_url"
fi
while IFS="$us" read -r rid rstatus rkind rpath rhost rexpect rskip; do
  if [ -n "$rskip" ]; then
    skipped=$((skipped + 1))
    printf '%s\t%s\t%s\t-\t%s\tSKIPPED\t-\t-\t%s\n' "$rid" "$rstatus" "$rkind" "$rexpect" "$rskip" >>"$results"
    continue
  fi
  if grep -Fxq -- "$rid" "$suite_ids"; then
    by=anvil; gwerr=""; crc=0
    code="$(awk -F'\t' -v id="$rid" '$1 == id { print $2; exit }' "$anvil_codes")"
    [ -n "$code" ] || code="-"
  else
    by=""
    IFS="$(printf '\t')" read -r code crc gwerr < <(probe "$rhost" "$rpath")
  fi
  note=""
  if [ "$code" = "-" ]; then
    res=FAIL; note="no result for this route in the Anvil report (06-acceptance/anvil/)"
  elif [ "$code" != 000 ] && [ "$crc" != 0 ]; then
    res=FAIL; note="transfer failed after the response status (curl exit $crc: truncated or timed out)"
  elif [ "$rexpect" = 503 ]; then
    if [ "$code" = 503 ]; then res=PASS; note="refused placeholder answers 503 (fail closed)"; else res=FAIL; note="refused placeholder should answer 503"; fi
  elif [ "$code" = 000 ]; then
    res=FAIL; note="no HTTP response from the evaluation gateway"
  elif [ "$code" -ge 500 ]; then
    res=FAIL
    if [ -n "$gwerr" ]; then note="gateway-authored error ($gwerr): backend not reachable or failing from the evaluation network"; else note="backend-authored 5xx"; fi
  else
    res=PASS
  fi
  [ -z "$by" ] || note="anvil step${note:+: $note}"
  if [ "$res" = PASS ]; then pass=$((pass + 1)); else fail=$((fail + 1)); fi
  printf '%s\t%s\t%s\t%s%s\t%s\t%s\t%s\t%s\t%s\n' "$rid" "$rstatus" "$rkind" "${rhost:+$rhost}" "$rpath" "$rexpect" "$res" "$code" "${gwerr:--}" "$note" >>"$results"
done <"$cfg/routes.list"
[ "$via" = container ] && docker logs "$container" >"$ev/edge.log" 2>&1 || true
column -t -s "$(printf '\t')" "$results" >&2 2>/dev/null || cat "$results" >&2
acc_label="curl route probes (Anvil not used)"
if [ "$tool" = anvil ] && [ "$anvil_n" -gt 0 ]; then
  # The version that ran: run-acceptance.sh only warns when it is not the catalog's.
  anvil_version="$("$anvil_bin" --version 2>/dev/null | sed -n '1s/^anvil \([0-9A-Za-z.+-]*\).*/\1/p' || true)"
  acc_label="Anvil ${anvil_version:-of unknown version} via integrations/anvil/run-acceptance.sh for $anvil_n route(s) (run-acceptance exit $anvil_rc), curl route probes for the others"
elif [ "$tool" = anvil ]; then
  acc_label="curl route probes (the generated Anvil suite had no route to carry; Anvil not run)"
fi
{
  echo "## 6. Acceptance"
  echo
  echo "Tool: **$acc_label**. PASS $pass · FAIL $fail · SKIPPED $skipped. Results: \`06-acceptance/results.tsv\`."
  echo "Expectation: every non-refused route answers with a status below 500 through the evaluation gateway;"
  echo "refused placeholders answer 503. A 5xx carrying \`X-Gateway-Error\` is written by the gateway itself"
  echo "(Edge docs/configuration.md \`FERRUM_DIAGNOSTIC_REFS\`), typically a backend the evaluation network cannot reach."
  echo
} >>"$summary"

# ---------------------------------------------------------------------------- steps 7-8: documents
step "7/8 cutover-plan.md and 8/8 rollback.md"
route_count="$(wc -l <"$cfg/routes.list" | tr -d ' ')"
error_list="$(grep '^ERROR' "$out/summary.txt" || true)"
cat >"$wd/cutover-plan.md" <<EOF
# Cutover plan: $from -> Ferrum Edge ($name)

Generated by \`integrations/migration/onboard.sh\`. **This plan changes nothing by itself.** Every traffic
change below is performed by a person, in the customer's DNS or load balancer, after the named approval.
Bastion never shifts production traffic and never modifies the source platform.

| Fact | Value |
|---|---|
| Source | \`$from\`, file sha256 \`$input_sha_before\` (unchanged by onboarding) |
| Conversion | ferrum-migrate $migrate_version exit $convert_rc; refused routes $refused; fail-closed placeholders $placeholders; error caveats $errors |
| Validation | \`ferrum-edge validate\` in \`$edge_image\`: exit $validate_rc |
| Evaluation | $via deployment, $base_url (loopback only); acceptance: $acc_label, PASS $pass / FAIL $fail / SKIPPED $skipped of $route_count routes |

## 0. Not in scope of the evaluation

- The evaluation used $([ "$https_enabled" = true ] && echo "an evaluation certificate ($tls_origin)" || echo "plaintext HTTP only").
  Production needs the real certificate delivered through the production environment's secret store (ADR-0006).
- The evaluation ran one file-mode Edge container. Production runs a Bastion-managed, **protected** environment
  (separate stack/environment, \`protected: true\`, approvals) deployed with \`ferrum-bastion deploy\`.
- Gateway resources in production are owned by GitForgeOps or the customer (ADR-0005). ferrum-migration emits
  file-mode resources, not GitForgeOps \`kind/spec\` trees. \`gitforgeops import --from-file\` is documented for
  gateway backup files. Neither upstream documents importing ferrum-migration output: import into an
  empty scratch directory, validate **this** tree, review, and land it as a pull request
  (docs/migration/README.md, "Hand-off to GitForgeOps").

## 1. Pre-checks (all must be true; record evidence)

- [ ] Every **error** caveat in \`02-convert/migration-report.md\` is resolved or explicitly accepted by the
      service owner (refused routes answer 503 by design and must be handled before cutover).
$(if [ -n "$error_list" ]; then printf '%s\n' "$error_list" | sed 's/^/      - /'; else echo "      - (none reported)"; fi)
- [ ] Every **warning** caveat reviewed (behaviour differs from the source).
- [ ] Acceptance in this evaluation passed with no FAIL rows (\`06-acceptance/results.tsv\`), and route
      probes were repeated against the production Ferrum environment before it receives traffic.
- [ ] Production Ferrum environment deployed, \`ferrum-bastion verify\` green, Edge \`/health\` ready on every
      instance, metrics scraped (integrations/observability), logs collected.
- [ ] Real frontend certificate installed; TLS checked from a client network (SNI, chain, expiry).
- [ ] Backends reachable from the production Ferrum network (no \`X-Gateway-Error\` 5xx in probes).
- [ ] DNS TTL of the affected records lowered to <= 60 s at least one old-TTL period before step 3.
- [ ] If GitForgeOps will own these gateway resources: \`gitforgeops validate\` passed on the tree imported from
      **this** \`02-convert/resources.yaml\` (not on an example), without removing or editing resources to make it
      pass, and that tree landed as a reviewed pull request. Otherwise: the production resources were validated
      with \`ferrum-edge validate\` in the production Edge version.
- [ ] Rollback (rollback.md) rehearsed; the source platform is unchanged and still serving 100 %.
- [ ] Baseline captured from the source platform: request rate, 5xx rate, p50/p95/p99 latency per route.

## 2. Approval gate A: start cutover

> **REQUIRES HUMAN APPROVAL** - service owner and on-call lead sign off on section 1 (name, time, ticket).

## 3. Traffic shift (weighted DNS records or load-balancer pool weights)

Use the mechanism the customer already runs (weighted DNS records, a load balancer with weighted target
groups/pools, or a traffic manager). Keep the source platform as the other weighted target throughout.

| Stage | Ferrum weight | Source weight | Minimum observation window | Gate before next stage |
|---|---|---|---|---|
| 3.1 | 1 % | 99 % | 30 min | **REQUIRES HUMAN APPROVAL** |
| 3.2 | 5 % | 95 % | 1 h | **REQUIRES HUMAN APPROVAL** |
| 3.3 | 25 % | 75 % | 2 h (include a peak period) | **REQUIRES HUMAN APPROVAL** |
| 3.4 | 50 % | 50 % | 24 h | **REQUIRES HUMAN APPROVAL** |
| 3.5 | 100 % | 0 % (source kept running) | 7 days | **REQUIRES HUMAN APPROVAL** to decommission |

At every stage: change only the weights, wait for DNS TTL / connection draining, then observe for the full
window before asking for the next approval. Any abort criterion -> rollback.md immediately (no approval
needed to roll back).

## 4. Success criteria (per stage, compared with the source baseline)

- 5xx rate on Ferrum <= source baseline + 0.1 percentage points; no responses with \`X-Gateway-Error\` above 0.05 %.
- p95 and p99 latency within 10 % of the source baseline for each migrated route.
- No TLS handshake failure increase; no certificate-expiry alerts (\`ferrum_tls_cert_expiry_seconds\`).
- Edge \`/health\` ready on all instances; no restarts; no error-level Edge log events without explanation.
- Refused routes (503 placeholders) receive no unexpected production traffic, or that traffic is accepted.

## 5. Abort criteria (roll back at once)

- Any success criterion violated for 5 consecutive minutes, a security control missing (auth, IP restriction,
  rate limit behaving less strictly than the source), or an unexplained 5xx spike.

## 6. Approval gate B: decommission the source

> **REQUIRES HUMAN APPROVAL** after stage 3.5 completes. Decommissioning is outside Bastion and outside this plan.
EOF

cat >"$wd/rollback.md" <<EOF
# Rollback: Ferrum Edge -> $from ($name)

The source platform is never modified by onboarding (input sha256 \`$input_sha_before\`), so rollback only moves
traffic back. **Rolling back needs no approval**; announce it in the incident channel.

## 1. Shift traffic back (minutes)

1. Set the Ferrum target weight to 0 % and the source weight to 100 % in the same DNS record set or
   load-balancer pool used for the cutover (plan section 3).
2. Wait one DNS TTL (lowered to <= 60 s in the pre-checks) and the load balancer's connection-draining time.
   Long-lived connections (WebSocket, HTTP/2, gRPC) stay until they close: Edge drains for
   \`FERRUM_SHUTDOWN_DRAIN_SECONDS\` (default 30 s) when stopped.
3. Confirm on the source platform that request rate and 5xx rate are back to the baseline; confirm Ferrum's
   request rate falls to ~0.
4. Keep the Ferrum environment running (at 0 %) for diagnosis. Capture Edge logs and metrics for the incident.

## 2. Evaluation environment teardown

$(if [ "$via" = bastion ]; then
  printf '%s\n' "Deployed with ferrum-bastion. From \`05-evaluation/\`:" "" '```' "ferrum-bastion destroy --env evaluation --confirm evaluation" '```' "" "(not protected; destroy acts only on managed resources, ADR-0005)."
else
  printf '%s\n' '```' "integrations/migration/onboard.sh --teardown --name $name --workdir $wd" '```' "" \
    "This removes container \`$container\` and network \`${project}-net\` (only objects labelled" \
    "\`$label_purpose\`). Artifacts in \`$wd\` are kept; delete the directory yourself when done."
fi)

## 3. Production Ferrum environment teardown (only if the migration is abandoned)

- Only after traffic is at 0 % for the agreed period and with **human approval**.
- \`ferrum-bastion destroy --env <production-env> --confirm <production-env> --allow-protected\`: acts only on
  Bastion-managed resources; databases and volumes are kept unless \`--delete-data\` is given (ADR-0005).
- DNS records and load-balancer pools are customer-owned: restore the original single-target configuration
  and the original TTL by hand.
EOF

# ---------------------------------------------------------------------------- finish
input_sha_after="$(pylib sha256 "$input_abs")"
[ "$input_sha_after" = "$input_sha_before" ] || die "$EXIT_MIGRATE" "the source file changed during onboarding (sha256 mismatch); this script never writes it, investigate"
{
  echo "## 7-8. Plans"
  echo
  echo "\`cutover-plan.md\` (human approval gates) and \`rollback.md\` written. Source file sha256 unchanged."
  echo
} >>"$summary"
if [ "$teardown_after" = 1 ]; then
  teardown_env
  record "Evaluation environment removed (\`--teardown-after\`)."
else
  record "Evaluation environment still running at $base_url. Remove it with \`onboard.sh --teardown --name $name --workdir $wd\`."
fi
log "summary: $summary"
if [ "$fail" -gt 0 ] || [ "$pass" -eq 0 ]; then
  log "acceptance FAILED ($pass passed, $fail failed, $skipped skipped) - see $results"
  exit "$EXIT_ACCEPT"
fi
log "done: acceptance passed ($pass passed, $skipped skipped). Cutover requires the approvals in $wd/cutover-plan.md"
