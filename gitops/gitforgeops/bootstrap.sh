#!/usr/bin/env bash
# Ferrum Bastion: GitForgeOps repository bootstrap (plan only unless explicitly told to act).
#
#   bootstrap.sh --owner OWNER --repo NAME --environments ENV[,ENV...] --gateway-url [ENV=]https://URL [options]
#
# Default mode is --dry-run: it prints, for GitForgeOps v1.7.0, the copy-at-release-commit steps, the
# bootstrap_repo_settings.py invocations, the environment secret NAMES, and the .gitforgeops/config.yaml it
# would commit. A dry run changes nothing and makes no network call. Acting needs BOTH --execute and
# --i-understand-this-modifies-github; either one alone is refused (exit 3).
#
# Ownership boundary (ADR-0005): Bastion provisions infrastructure and deploys applications; GitForgeOps
# owns gateway resources (Proxy, Consumer, Upstream, PluginConfig) through pull requests and its .state
# ledger. This script only prepares the GitForgeOps repository; it never writes a gateway resource and never
# calls a gateway admin API. See gitops/gitforgeops/README.md.
#
# Exit codes: 0 plan printed (and validated when asked) or execute finished · 2 usage or invalid input ·
# 3 refused (ownership conflict, a stack whose suite pins another GitForgeOps release, or --execute without
# its acknowledgement flag) · 4 the generated .gitforgeops/config.yaml failed upstream validation · 5 an --execute step failed · 8 prerequisite missing.
set -euo pipefail

# Pinned GitForgeOps release (catalog/products/gitforgeops.yaml; checked against the catalog at startup).
readonly GFO_TAG="v1.7.0"
readonly GFO_SHA="93240bf4239da0b1ea4fc7a404f34948dd6af1d1"
readonly GFO_DIGEST="sha256:cefa22add2cf10b8cb77ca8245c3ec8de2f648872ab1dd4ebe2cd6f216a56584"
readonly GFO_IMAGE="docker.io/ferrumedge/ferrum-edge-git-forge-ops@${GFO_DIGEST}"
readonly GFO_UPSTREAM="https://github.com/ferrum-edge/ferrum-edge-git-forge-ops.git"
readonly CONFIG_BRANCH="gitforgeops/bootstrap-config"
readonly EXIT_USAGE=2 EXIT_REFUSED=3 EXIT_INVALID_CONFIG=4 EXIT_STEP=5 EXIT_PREREQ=8

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
readonly script_dir repo_root

owner="" repo="" environments_csv="" visibility="" namespace="" ownership_mode=""
nexus_shares="" nexus_assumed=0 stack="" state_app_id="" out_dir="" workdir="" validate_config=0
execute=0 acknowledged=0 dry_run_flag=0
gateway_specs=() reviewers=() reviewer_teams=()

log() { printf '[bootstrap] %s\n' "$*" >&2; }
die() { local code="$1"; shift; printf '[bootstrap] ERROR: %s\n' "$*" >&2; exit "$code"; }
say() { printf '%s\n' "$*"; }

usage() {
  cat <<'EOF'
usage: bootstrap.sh --owner OWNER --repo NAME --environments ENV[,ENV...] --gateway-url [ENV=]https://URL [options]

required:
  --owner OWNER                  GitHub user or organization that will own the new repository
  --repo NAME                    repository name (must not exist yet)
  --environments E1,E2           GitForgeOps deployment environments (= GitHub Environment names)
  --gateway-url [ENV=]URL        Edge admin API base URL (https:// only); repeat ENV=URL per environment,
                                 or give one URL for every environment
options:
  --visibility private|internal|public   new repository visibility (default private)
  --namespace NS                 Edge namespace the repository manages (default: products.edge.namespace
                                 of --stack, otherwise ferrum)
  --ownership-mode shared|exclusive      GitForgeOps ownership.mode (default shared; see README)
  --nexus-shares-namespace yes|no        whether Ferrum Nexus writes the same Edge namespace
                                 (default: read from --stack, otherwise assumed yes)
  --stack FILE                   ferrum-stack.yaml to read products.gitforgeops / products.nexus from
  --reviewer LOGIN               required environment reviewer (repeatable)
  --reviewer-team ORG/SLUG       required environment reviewer team (repeatable)
  --state-writer-app-id N        numeric App ID of the state-writer GitHub App (required for --execute)
  --out DIR                      also write the planned .gitforgeops/config.yaml and overlay directories
                                 into DIR (new or empty)
  --validate-config              validate the planned config with the pinned gitforgeops image
                                 (docker, --network none; needs --out)
  --workdir DIR                  --execute only: where the repository copy is built (default
                                 ./gitforgeops-bootstrap-<repo>; must not exist)
  --dry-run                      print the plan only (the default)
  --execute --i-understand-this-modifies-github
                                 create the repository, apply the settings baseline, set
                                 FERRUM_GATEWAY_URL and open the configuration pull request
environment: BASTION_PYTHON      interpreter with PyYAML for --stack (default python3)
EOF
}

need_arg() { [ "$#" -ge 2 ] && [ -n "$2" ] || die "$EXIT_USAGE" "$1 needs a value"; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --owner) need_arg "$@"; owner="$2"; shift 2 ;;
    --repo) need_arg "$@"; repo="$2"; shift 2 ;;
    --environments) need_arg "$@"; environments_csv="$2"; shift 2 ;;
    --gateway-url) need_arg "$@"; gateway_specs+=("$2"); shift 2 ;;
    --visibility) need_arg "$@"; visibility="$2"; shift 2 ;;
    --namespace) need_arg "$@"; namespace="$2"; shift 2 ;;
    --ownership-mode) need_arg "$@"; ownership_mode="$2"; shift 2 ;;
    --nexus-shares-namespace) need_arg "$@"; nexus_shares="$2"; shift 2 ;;
    --stack) need_arg "$@"; stack="$2"; shift 2 ;;
    --reviewer) need_arg "$@"; reviewers+=("$2"); shift 2 ;;
    --reviewer-team) need_arg "$@"; reviewer_teams+=("$2"); shift 2 ;;
    --state-writer-app-id) need_arg "$@"; state_app_id="$2"; shift 2 ;;
    --out) need_arg "$@"; out_dir="$2"; shift 2 ;;
    --workdir) need_arg "$@"; workdir="$2"; shift 2 ;;
    --validate-config) validate_config=1; shift ;;
    --dry-run) dry_run_flag=1; shift ;;
    --execute) execute=1; shift ;;
    --i-understand-this-modifies-github) acknowledged=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "$EXIT_USAGE" "unknown argument: $1" ;;
  esac
done

# --- the two-flag gate comes first: nothing below runs half-authorized ----------------------------------
if [ "$execute" -eq 1 ] && [ "$dry_run_flag" -eq 1 ]; then
  die "$EXIT_USAGE" "--dry-run and --execute are mutually exclusive"
fi
if [ "$execute" -eq 1 ] && [ "$acknowledged" -ne 1 ]; then
  die "$EXIT_REFUSED" "--execute modifies GitHub (creates $owner/$repo, writes rulesets, environments and a secret); refused without --i-understand-this-modifies-github"
fi
if [ "$acknowledged" -eq 1 ] && [ "$execute" -ne 1 ]; then
  die "$EXIT_REFUSED" "--i-understand-this-modifies-github does nothing on its own; refused without --execute (the default is a dry run)"
fi

# --- catalog cross-check: the pins above must be the catalog's ------------------------------------------
catalog="$repo_root/catalog/products/gitforgeops.yaml"
if [ -f "$catalog" ]; then
  if ! grep -q "commit: $GFO_SHA" "$catalog" || ! grep -q "digest: $GFO_DIGEST" "$catalog"; then
    die "$EXIT_PREREQ" "pinned GitForgeOps commit/digest in bootstrap.sh differ from $catalog; update both together"
  fi
else
  log "note: $catalog not found; using the pins built into this script ($GFO_TAG $GFO_SHA)"
fi

# --- --stack: read products.gitforgeops / products.nexus (schemas/ferrum-stack.v1alpha1.schema.json) -----
stack_nexus="" stack_nexus_reason=""
if [ -n "$stack" ]; then
  [ -f "$stack" ] || die "$EXIT_USAGE" "--stack $stack: no such file"
  py="${BASTION_PYTHON:-python3}"
  command -v "$py" >/dev/null 2>&1 || die "$EXIT_PREREQ" "--stack needs Python with PyYAML ($py not found; set BASTION_PYTHON)"
  stack_facts="$("$py" -I "$script_dir/lib/read_stack.py" "$stack" "$repo_root/profiles")" \
    || die "$EXIT_PREREQ" "could not use $stack (see above; if PyYAML is missing, set BASTION_PYTHON to an interpreter that has it)"
  fact() { printf '%s\n' "$stack_facts" | sed -n "s/^$1=//p"; }
  # A GitForgeOps release supports only the Edge release of its own suite, and this script can copy one release.
  suite="$(fact suite)" suite_file="$repo_root/catalog/releases/$(fact suite).yaml"
  [ -n "$suite" ] && [ -f "$suite_file" ] || die "$EXIT_USAGE" "$stack: spec.suite '$suite' is not a suite of this catalog"
  suite_gfo="$(sed -n '/^  products:/,/^  [a-z]/s/^    gitforgeops: *//p' "$suite_file" | tr -d "\"'")"
  [ "v$suite_gfo" = "$GFO_TAG" ] || die "$EXIT_REFUSED" "$stack runs suite $suite, which pins GitForgeOps $suite_gfo; this script sets up $GFO_TAG, which does not support that suite's Edge. Move the stack to a suite with GitForgeOps $GFO_TAG first (docs/guides/upgrading.md), or run the bootstrap.sh of a Bastion release that pins v$suite_gfo"
  # Stack values fill unset flags; a flag that contradicts the stack is refused rather than silently winning.
  merge() {
    local flag="$1" current="$2" from_stack="$3"
    if [ -n "$current" ] && [ -n "$from_stack" ] && [ "$current" != "$from_stack" ]; then
      die "$EXIT_USAGE" "$flag '$current' contradicts $stack ('$from_stack')"
    fi
    printf '%s' "${current:-$from_stack}"
  }
  owner="$(merge --owner "$owner" "$(fact owner)")"
  repo="$(merge --repo "$repo" "$(fact repo)")"
  visibility="$(merge --visibility "$visibility" "$(fact visibility)")"
  ownership_mode="$(merge --ownership-mode "$ownership_mode" "$(fact ownership_mode)")"
  environments_csv="$(merge --environments "$environments_csv" "$(fact environments)")"
  stack_nexus="$(fact nexus_enabled)"
  stack_nexus_reason="$(fact nexus_reason)"
  [ "$(fact gfo_enabled)" = "false" ] && log "note: $stack sets products.gitforgeops.enabled: false"
fi
visibility="${visibility:-private}"

# --- input validation (patterns cite their upstream rule) ------------------------------------------------
[ -n "$owner" ] || { usage >&2; die "$EXIT_USAGE" "--owner is required"; }
[ -n "$repo" ] || { usage >&2; die "$EXIT_USAGE" "--repo is required"; }
[ -n "$environments_csv" ] || { usage >&2; die "$EXIT_USAGE" "--environments is required"; }
# GitHub login rules (same check as GFO's GITFORGEOPS_ACTOR, docs/reference.md "Credential recipients").
[[ "$owner" =~ ^[A-Za-z0-9]([A-Za-z0-9-]{0,38})$ ]] || die "$EXIT_USAGE" "--owner '$owner' is not a GitHub login"
[[ "$repo" =~ ^[A-Za-z0-9._-]{1,100}$ ]] && [ "$repo" != "." ] && [ "$repo" != ".." ] \
  || die "$EXIT_USAGE" "--repo '$repo' is not a valid repository name"
case "$visibility" in private|internal|public) ;; *) die "$EXIT_USAGE" "--visibility must be private, internal or public" ;; esac
# Edge namespace pattern (schemas/ferrum-stack.v1alpha1.schema.json products.edge.namespace).
[ -z "$namespace" ] || [[ "$namespace" =~ ^[a-z0-9]([a-z0-9_-]{0,62})$ ]] \
  || die "$EXIT_USAGE" "--namespace '$namespace' is not a valid Edge namespace"
[ -z "$state_app_id" ] || [[ "$state_app_id" =~ ^[1-9][0-9]{0,18}$ ]] || die "$EXIT_USAGE" "--state-writer-app-id must be a positive integer"
for login in ${reviewers[@]+"${reviewers[@]}"}; do
  [[ "$login" =~ ^[A-Za-z0-9]([A-Za-z0-9-]{0,38})$ ]] || die "$EXIT_USAGE" "--reviewer '$login' is not a GitHub login"
done
for team in ${reviewer_teams[@]+"${reviewer_teams[@]}"}; do
  [[ "$team" =~ ^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9._-]{1,100}$ ]] || die "$EXIT_USAGE" "--reviewer-team '$team' must be ORG/SLUG"
done

envs=()
IFS=',' read -r -a raw_envs <<<"$environments_csv"
for env in "${raw_envs[@]}"; do
  [ -n "$env" ] || die "$EXIT_USAGE" "--environments has an empty entry"
  # src/config/repo_config.rs (v1.0.1): name pattern, `-monitor` suffix, `release` and `settings-audit`
  # reserved in any case. GitHub compares environment names case-insensitively.
  [[ "$env" =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$ ]] \
    || die "$EXIT_USAGE" "environment '$env' must match ^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$ (GitForgeOps README, config keys)"
  lower="$(printf '%s' "$env" | tr '[:upper:]' '[:lower:]')"
  case "$lower" in
    *-monitor) die "$EXIT_USAGE" "environment '$env': the -monitor suffix is reserved for drift monitoring (repo_config.rs MONITORING_ENVIRONMENT_SUFFIX)" ;;
    release|settings-audit) die "$EXIT_USAGE" "environment '$env' is reserved by GitForgeOps (repo_config.rs RELEASE_ENVIRONMENT / SETTINGS_AUDIT_ENVIRONMENT)" ;;
  esac
  for seen in ${envs[@]+"${envs[@]}"}; do
    [ "$(printf '%s' "$seen" | tr '[:upper:]' '[:lower:]')" != "$lower" ] || die "$EXIT_USAGE" "environment '$env' is listed twice (GitHub ignores case)"
  done
  envs+=("$env")
done

# --- Edge namespace: one plan has one, so every environment must be deployed with it -----------------------
if [ -n "$stack" ]; then
  stack_namespace="$(fact edge_namespace)"
  one_namespace="$(printf '%s\n' "$stack_facts" | sed -n 's/^edge_namespace\(\.[^=]*\)\{0,1\}=//p' | sort -u)"
  advice="This script plans one namespace for all environments"
  for env in "${envs[@]}"; do
    env_namespace="$(fact "edge_namespace\.$env")"
    if [ -z "$env_namespace" ]; then
      # Not an environment of the stack: only a namespace that all of the stack's have is certain.
      case "$one_namespace" in
        *$'\n'*) die "$EXIT_USAGE" "environment '$env' is not in $stack, whose environments have different Edge namespaces ($(printf '%s' "$one_namespace" | tr '\n' ' ')). Use the environment names of the stack, or run this script without --stack" ;;
      esac
      env_namespace="$stack_namespace"
    fi
    if [ -z "$namespace" ]; then
      [ "$env_namespace" = "$stack_namespace" ] \
        || die "$EXIT_USAGE" "environment '$env' has the Edge namespace '$env_namespace' in $stack, but products.edge.namespace of the stack is '$stack_namespace'. $advice: pass --namespace $env_namespace if all of them have it, otherwise run it without --stack, once per namespace"
    elif [ "$(fact edge_namespace_set)" = true ] && [ "$env_namespace" != "$namespace" ]; then
      die "$EXIT_USAGE" "--namespace '$namespace' contradicts $stack: environment '$env' has the Edge namespace '$env_namespace'. $advice: pass the one that all of them have, otherwise run it without --stack, once per namespace"
    fi
  done
  namespace="${namespace:-$stack_namespace}"
fi
namespace="${namespace:-ferrum}"

valid_url() {
  # https only (GFO docs/reference.md: FERRUM_GATEWAY_URL "must be https://"); no credentials, query or
  # fragment; nothing a shell or YAML could reinterpret.
  local url="$1" rest
  [[ "$url" =~ ^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$ ]] || return 1
  rest="${url#https://}"
  case "$rest" in *@*|*\?*|*\#*) return 1 ;; esac
  return 0
}
default_url=""
url_envs=() url_values=()
for spec in ${gateway_specs[@]+"${gateway_specs[@]}"}; do
  if [[ "$spec" =~ ^([A-Za-z0-9][A-Za-z0-9_-]{0,63})=(.*)$ ]]; then
    env="${BASH_REMATCH[1]}" url="${BASH_REMATCH[2]}"
    valid_url "$url" || die "$EXIT_USAGE" "--gateway-url for '$env' must be https://HOST[:PORT][/PATH] without credentials, query or fragment"
    found=0
    for e in "${envs[@]}"; do [ "$e" = "$env" ] && found=1; done
    [ "$found" -eq 1 ] || die "$EXIT_USAGE" "--gateway-url names '$env', which is not in --environments"
    for e in ${url_envs[@]+"${url_envs[@]}"}; do [ "$e" != "$env" ] || die "$EXIT_USAGE" "--gateway-url given twice for '$env'"; done
    url_envs+=("$env"); url_values+=("$url")
  else
    valid_url "$spec" || die "$EXIT_USAGE" "--gateway-url must be https://HOST[:PORT][/PATH] without credentials, query or fragment"
    [ -z "$default_url" ] || die "$EXIT_USAGE" "only one --gateway-url without ENV= is allowed"
    default_url="$spec"
  fi
done
url_for() {
  local i
  for i in ${url_envs[@]+"${!url_envs[@]}"}; do
    [ "${url_envs[$i]}" = "$1" ] && { printf '%s' "${url_values[$i]}"; return 0; }
  done
  printf '%s' "$default_url"
}
for env in "${envs[@]}"; do
  [ -n "$(url_for "$env")" ] || die "$EXIT_USAGE" "no --gateway-url for environment '$env' (GitForgeOps api mode needs FERRUM_GATEWAY_URL per environment)"
done

# --- ownership mode (ADR-0005; Bastion validation rule BST-3020) -----------------------------------------
case "$nexus_shares" in
  yes|no) nexus_reason="--nexus-shares-namespace $nexus_shares" ;;
  "")
    if [ -n "$stack_nexus" ]; then
      if [ "$stack_nexus" = "true" ]; then nexus_shares=yes; else nexus_shares=no; fi
      nexus_reason="$stack: Nexus enabled=$stack_nexus ($stack_nexus_reason)"
    else
      nexus_shares=yes nexus_assumed=1
      nexus_reason="not stated (no --stack, no --nexus-shares-namespace): assumed yes, the safe answer"
    fi ;;
  *) die "$EXIT_USAGE" "--nexus-shares-namespace must be yes or no" ;;
esac
case "$ownership_mode" in
  "") ownership_mode=shared ;;
  shared) ;;
  exclusive)
    if [ "$nexus_shares" = "yes" ]; then
      die "$EXIT_REFUSED" "ownership.mode exclusive refused: Ferrum Nexus writes (or, when not stated, may write) proxies and consumers in the same Edge namespace, and an exclusive apply prunes every row the repository did not declare (ADR-0005; Bastion BST-3020; Nexus docs/operations.md 'Sharing the namespace with GitForgeOps'). Use shared. [$nexus_reason]"
    fi ;;
  *) die "$EXIT_USAGE" "--ownership-mode must be shared or exclusive" ;;
esac
if [ "$ownership_mode" = "shared" ]; then
  if [ "$nexus_shares" = "yes" ]; then
    ownership_why="shared, because Ferrum Nexus shares (or may share) Edge namespace '$namespace' [$nexus_reason]: an exclusive apply would delete Nexus-created proxies and consumers (ADR-0005, BST-3020); shared touches only what this repository applied (its .state ledger)"
  else
    ownership_why="shared (GitForgeOps default and upstream's advice for a newly adopted namespace; switch to exclusive only after a clean apply, README 'Adopting an existing gateway') [$nexus_reason]"
  fi
else
  ownership_why="exclusive over namespace '$namespace' [$nexus_reason]: every row in it that the repository does not declare is deleted on apply (subject to large_prune_threshold_percent)"
fi

# --- execute-only prerequisites ---------------------------------------------------------------------------
if [ "$execute" -eq 1 ]; then
  [ -n "$state_app_id" ] || die "$EXIT_USAGE" "--execute needs --state-writer-app-id (create the App first; README step 2)"
  [ "${#reviewers[@]}" -gt 0 ] || [ "${#reviewer_teams[@]}" -gt 0 ] \
    || die "$EXIT_USAGE" "--execute needs --reviewer or --reviewer-team (upstream bootstrap reports BLOCKED without one)"
  for tool in git tar gh python3 docker; do
    command -v "$tool" >/dev/null 2>&1 || die "$EXIT_PREREQ" "$tool is required for --execute"
  done
  workdir="${workdir:-./gitforgeops-bootstrap-$repo}"
  [ ! -e "$workdir" ] || die "$EXIT_USAGE" "--workdir $workdir already exists"
  validate_config=1
fi
if [ "$validate_config" -eq 1 ] && [ "$execute" -ne 1 ]; then
  [ -n "$out_dir" ] || die "$EXIT_USAGE" "--validate-config needs --out DIR (a directory Docker can mount)"
fi
if [ -n "$out_dir" ] && [ -e "$out_dir" ] && [ -n "$(find "$out_dir" -mindepth 1 -maxdepth 1 2>/dev/null | head -n 1)" ]; then
  die "$EXIT_USAGE" "--out $out_dir must be new or empty"
fi

# --- rendering ---------------------------------------------------------------------------------------------
q() { printf '%q' "$1"; }
slug="$owner/$repo"

render_config() {
  say "# GitForgeOps repository configuration (GitForgeOps $GFO_TAG; keys: upstream README 'config keys' table,"
  say "# parser src/config/repo_config.rs; unknown keys are rejected). Generated by Ferrum Bastion"
  say "# gitops/gitforgeops/bootstrap.sh. Each environment name equals its GitHub Environment name."
  say "# Never put a URL, secret name or credential in this file (upstream quickstart step 4)."
  say "#"
  say "# ownership.mode: $ownership_mode"
  if [ "$ownership_mode" = "shared" ] && [ "$nexus_shares" = "yes" ]; then
    if [ "$nexus_assumed" -eq 1 ]; then
      say "#   Whether Ferrum Nexus writes this Edge namespace was not stated, so shared is used: if it does,"
    else
      say "#   Ferrum Nexus writes proxies and consumers in this Edge namespace:"
    fi
    say "#   an exclusive apply would delete Nexus-created rows (ADR-0005; Bastion validation BST-3020)."
    say "#   Keep shared while Nexus is enabled."
  fi
  say "version: 1"
  say ""
  say "environments:"
  local env
  for env in "${envs[@]}"; do
    say "  $env:"
    say "    overlay: $env"
    say "    apply_strategy: incremental"
    say "    ownership:"
    say "      mode: $ownership_mode"
    if [ "$ownership_mode" = "exclusive" ]; then
      say "      namespaces: [$namespace]"
    fi
  done
  say ""
  say "default_environment: ${envs[0]}"
}

write_layout() {
  # Planned files plus an empty resources/<ns>/ so the layout validates on its own; in the real
  # repository resources/ comes from the template.
  local dir="$1" env
  mkdir -p "$dir/.gitforgeops" "$dir/resources/$namespace"
  render_config >"$dir/.gitforgeops/config.yaml"
  for env in "${envs[@]}"; do
    mkdir -p "$dir/overlays/$env/$namespace/proxies"
    : >"$dir/overlays/$env/$namespace/proxies/.gitkeep"
  done
}

validate_layout() {
  # Upstream parser, not a schema: GitForgeOps ships no JSON schema for .gitforgeops/config.yaml
  # (contracts/ferrum-contracts/schemas/ holds only gitforgeops-resource/v1.schema.json, for resource
  # files). The pinned image parses it strictly (unknown keys fail) and applies the name rules.
  local dir="$1" got want env abs
  command -v docker >/dev/null 2>&1 || die "$EXIT_PREREQ" "docker is required to validate the configuration"
  abs="$(cd "$dir" && pwd)"
  local run=(docker run --rm --network none --read-only --tmpfs /tmp --cap-drop ALL
             --security-opt no-new-privileges --user "$(id -u):$(id -g)" -v "$abs:/repo:ro" -w /repo "$GFO_IMAGE")
  got="$("${run[@]}" envs --format json)" || die "$EXIT_INVALID_CONFIG" "gitforgeops envs rejected the configuration"
  want="[$(printf '"%s"\n' "${envs[@]}" | LC_ALL=C sort | paste -sd, -)]"
  [ "$got" = "$want" ] || die "$EXIT_INVALID_CONFIG" "gitforgeops envs returned $got, expected $want"
  log "gitforgeops envs --format json: $got"
  for env in "${envs[@]}"; do
    "${run[@]}" --env "$env" validate >&2 || die "$EXIT_INVALID_CONFIG" "gitforgeops --env $env validate failed"
  done
  log "configuration validated with $GFO_IMAGE (envs + validate per environment, --network none)"
}

bootstrap_args() {
  # upstream .github/scripts/bootstrap_repo_settings.py argparse (v1.0.1, lines 1766-1815)
  local env login team
  printf '%s\n' --repo "$slug"
  printf '%s\n' --state-writer-app-id "${state_app_id:-APP_ID}"
  for env in "${envs[@]}"; do printf '%s\n' --environment "$env"; done
  if [ "${#reviewers[@]}" -eq 0 ] && [ "${#reviewer_teams[@]}" -eq 0 ]; then
    printf '%s\n' --reviewer SECOND-MAINTAINER
  fi
  for login in ${reviewers[@]+"${reviewers[@]}"}; do printf '%s\n' --reviewer "$login"; done
  for team in ${reviewer_teams[@]+"${reviewer_teams[@]}"}; do printf '%s\n' --reviewer-team "$team"; done
}
quoted_bootstrap_args() {
  local a out=""
  while IFS= read -r a; do out+=" $(q "$a")"; done < <(bootstrap_args)
  printf '%s' "${out# }"
}

print_plan() {
  local env mode_note w
  if [ "$execute" -eq 1 ]; then mode_note="EXECUTE (the steps marked [run] are performed in order)"; else
    mode_note="DRY RUN (nothing was changed and no network call was made)"; fi
  w="${workdir:-./gitforgeops-bootstrap-$repo}"
  say "# GitForgeOps bootstrap plan for $slug"
  say "# mode:          $mode_note"
  say "# GitForgeOps:   $GFO_TAG, source commit $GFO_SHA, image $GFO_IMAGE"
  say "# repository:    $slug ($visibility)    namespace: $namespace"
  say "# environments:  ${envs[*]}"
  say "# ownership:     $ownership_why"
  say ""
  say "== 1. Create the repository at the release commit [run] (upstream release/README.md) =="
  say "# Not 'gh repo create --template' / 'Use this template': GitHub copies the template's current default"
  say "# branch, which may be ahead of the release; upstream requires the copy to start at the verified commit."
  if [ "$visibility" != "public" ]; then
    say "# $visibility repository: GitHub Environments need Pro, Team or Enterprise and required reviewers need"
    say "# Enterprise (upstream docs/quickstart.md section 0); otherwise step 3 fails with GitHub's own error."
  fi
  say "W=$(q "$w")"
  say "git clone --no-checkout $GFO_UPSTREAM \"\$W/gitforgeops-upstream\""
  say "test \"\$(git -C \"\$W/gitforgeops-upstream\" rev-parse '$GFO_TAG^{commit}')\" = $GFO_SHA"
  say "mkdir \"\$W/$repo\""
  say "git -C \"\$W/gitforgeops-upstream\" archive $GFO_SHA | tar -x -C \"\$W/$repo\""
  say "cd \"\$W/$repo\""
  say "git init -b main && git add -A && git commit -m 'Adopt GitForgeOps $GFO_TAG baseline'"
  say "gh repo create $slug --$visibility --source . --push"
  say "python3 .github/scripts/template_update.py detect-baseline --write"
  say "git add .gitforgeops/baseline.json && git commit -m 'Record upstream template baseline' && git push"
  say ""
  say "== 2. State-writer GitHub App [manual, before step 3] (upstream docs/quickstart.md section 2) =="
  say "# Settings > Developer settings > GitHub Apps > New GitHub App: Contents read and write as the only write"
  say "# permission, no webhook, repository access limited to $slug. Install it, note the App ID, generate a"
  say "# private key (it becomes GITFORGEOPS_STATE_APP_PRIVATE_KEY in step 5)."
  say "gh variable set GITFORGEOPS_STATE_APP_ID --repo $slug --body ${state_app_id:-APP_ID}   # step 3 also sets it"
  say ""
  say "== 3. Settings baseline [run] (upstream .github/scripts/bootstrap_repo_settings.py) =="
  say "export GH_TOKEN=\"\$(gh auth token)\"   # an account with admin on $slug; the value is never printed"
  say "python3 .github/scripts/bootstrap_repo_settings.py $(quoted_bootstrap_args)            # plan"
  say "python3 .github/scripts/bootstrap_repo_settings.py $(quoted_bootstrap_args) --apply    # write"
  say "# Then confirm the applied plan lists CREATE|UPDATE|UNCHANGED environment <name> for: ${envs[*]}"
  say "# An organization owner must also create the trusted-workflows ruleset (upstream"
  say "# docs/github-launch-controls.md section 2a); the script prints it but cannot write it."
  if [ "${#reviewers[@]}" -eq 0 ] && [ "${#reviewer_teams[@]}" -eq 0 ]; then
    say "# WARNING: no --reviewer/--reviewer-team given; SECOND-MAINTAINER is a placeholder. Upstream reports"
    say "# BLOCKED for an environment without a required reviewer (prevent_self_review: true)."
  fi
  say ""
  say "== 4. Repository configuration on a branch + pull request [run] (upstream docs/quickstart.md section 4) =="
  say "# .gitforgeops/config.yaml:"
  render_config | sed 's/^/#   /'
  say "git switch -c $CONFIG_BRANCH"
  say "mkdir -p .gitforgeops   # then write the file above to .gitforgeops/config.yaml"
  for env in "${envs[@]}"; do
    say "mkdir -p overlays/$env/$namespace/proxies && touch overlays/$env/$namespace/proxies/.gitkeep"
  done
  say "git add .gitforgeops/config.yaml overlays && git commit -m 'Configure GitForgeOps environments'"
  say "git push -u origin $CONFIG_BRANCH"
  say "gh pr create --repo $slug --base main --head $CONFIG_BRANCH --title 'Configure GitForgeOps environments' --body 'Generated by Ferrum Bastion gitops/gitforgeops/bootstrap.sh'"
  say "# Do NOT merge before step 5: merging the configuration starts apply-on-merge.yml for every environment."
  say ""
  say "== 5. Environment secrets: names only; values never pass through this script =="
  say "# (upstream bootstrap_repo_settings.py ENVIRONMENT_SECRETS, docs/reference.md 'GitHub Environment secrets')"
  for env in "${envs[@]}"; do
    say "# environment $env"
    say "printf '%s' $(q "$(url_for "$env")") | gh secret set FERRUM_GATEWAY_URL --repo $slug --env $env   # [run]"
    say "gh secret set FERRUM_ADMIN_JWT_SECRET --repo $slug --env $env              # = the gateway's admin signing secret (Bastion: secrets.edgeAdminJwt)"
    say "gh secret set GITFORGEOPS_STATE_APP_PRIVATE_KEY --repo $slug --env $env < app-private-key.pem"
    say "gh secret set FERRUM_ADMIN_JWT_VIEWER_SECRET --repo $slug --env $env       # drift check; the gateway's distinct viewer key"
    say "gh secret set FERRUM_GH_PROVISIONER_TOKEN --repo $slug --env $env          # credential broker (alloc=generate / rotate)"
  done
  say "gh secret set SETTINGS_AUDIT_TOKEN --repo $slug --env settings-audit        # Administration: read"
  say "# Optional, but must equal the gateway when it sets them: FERRUM_ADMIN_JWT_ISSUER, FERRUM_ADMIN_JWT_ROLE,"
  say "#   FERRUM_ADMIN_JWT_AUDIENCE, FERRUM_ADMIN_JWT_TTL_SECS, FERRUM_GATEWAY_CA_CERT,"
  say "#   FERRUM_GATEWAY_CLIENT_CERT + FERRUM_GATEWAY_CLIENT_KEY, FERRUM_VERIFY_BASE_URL."
  say "# Never set FERRUM_CREDS_BUNDLE / FERRUM_CREDS_BUNDLE_N: the broker writes them."
  say "# Each 'gh secret set' without --body prompts for the value (or reads stdin); never put a value in argv."
  say ""
  say "== 6. Local checks, then merge the pull request (upstream README 'CLI') =="
  say "gitforgeops envs --format json"
  for env in "${envs[@]}"; do
    say "gitforgeops --env $env validate"
    say "gitforgeops --env $env plan       # needs FERRUM_GATEWAY_URL / FERRUM_ADMIN_JWT_SECRET for $env in your shell"
  done
}

# --- dry run -------------------------------------------------------------------------------------------------
if [ "$execute" -ne 1 ]; then
  print_plan
  if [ -n "$out_dir" ]; then
    write_layout "$out_dir"
    log "wrote $out_dir/.gitforgeops/config.yaml and overlays/<env>/$namespace/proxies/.gitkeep"
  fi
  if [ "$validate_config" -eq 1 ]; then
    validate_layout "$out_dir"
  fi
  exit 0
fi

# --- execute (both flags given) ------------------------------------------------------------------------------
# Every command below is the same as the [run] lines of the plan, run as argument vectors. Secrets other
# than FERRUM_GATEWAY_URL are never read, set or printed; the operator sets them (step 5).
step_fail() { die "$EXIT_STEP" "$1 failed; GitHub may be partially configured: re-run the remaining printed steps by hand"; }
# run_step LABEL FUNCTION: run a multi-command step in a subshell with errexit in force and map any failure
# to step_fail. Never write `( ... ) || step_fail` for such a group: Bash ignores errexit for every command of
# a compound command that is the left operand of `||` (or an `if` condition), even after `set -e` inside it,
# so a failure before the group's last command would be lost and later steps would still run.
run_step() {
  local label="$1" rc
  shift
  set +e
  ( set -euo pipefail; "$@" )
  rc=$?
  set -e
  [ "$rc" -eq 0 ] || step_fail "$label"
}
print_plan

log "pre-flight: gh authentication and repository absence (read-only)"
gh auth status >/dev/null 2>&1 || die "$EXIT_PREREQ" "gh is not authenticated"
if probe_err="$(gh api "repos/$slug" --silent 2>&1)"; then
  die "$EXIT_REFUSED" "$slug already exists; this script only creates new repositories"
fi
case "$probe_err" in *"HTTP 404"*) ;; *) die "$EXIT_PREREQ" "could not confirm that $slug does not exist (gh api error)";; esac

mkdir -p "$workdir"
workdir="$(cd "$workdir" && pwd)"
up="$workdir/gitforgeops-upstream" tree="$workdir/$repo"

log "[1] copy GitForgeOps $GFO_TAG at $GFO_SHA"
git clone --quiet --no-checkout "$GFO_UPSTREAM" "$up" || step_fail "git clone"
[ "$(git -C "$up" rev-parse "$GFO_TAG^{commit}")" = "$GFO_SHA" ] || die "$EXIT_STEP" "$GFO_TAG does not resolve to $GFO_SHA upstream; stopping"
mkdir "$tree"
git -C "$up" archive "$GFO_SHA" | tar -x -C "$tree" || step_fail "git archive"

log "[4 pre-check] validate the configuration against the template tree before anything is created"
check="$workdir/validate-tree"
mkdir "$check"
git -C "$up" archive "$GFO_SHA" | tar -x -C "$check" || step_fail "git archive (validation copy)"
write_layout "$check"
validate_layout "$check"

log "[1] create $slug"
step1_create_repository() {
  cd "$tree"
  git init --quiet -b main
  git add -A
  git commit --quiet -m "Adopt GitForgeOps $GFO_TAG baseline"
  gh repo create "$slug" "--$visibility" --source . --push
  python3 .github/scripts/template_update.py detect-baseline --write
  git add .gitforgeops/baseline.json
  # `git diff --quiet` exits 1 for staged changes; any other non-zero status is an error, not "changed".
  local staged=0
  git diff --cached --quiet || staged=$?
  case "$staged" in
    0) ;;
    1)
      git commit --quiet -m "Record upstream template baseline"
      git push --quiet
      ;;
    *) return "$staged" ;;
  esac
}
run_step "step 1 (repository creation)" step1_create_repository

log "[3] settings baseline: plan, then --apply"
bargs=()
while IFS= read -r a; do bargs+=("$a"); done < <(bootstrap_args)
step3_settings_baseline() {
  cd "$tree"
  GH_TOKEN="$(gh auth token)"
  export GH_TOKEN
  python3 .github/scripts/bootstrap_repo_settings.py "${bargs[@]}"
  python3 .github/scripts/bootstrap_repo_settings.py "${bargs[@]}" --apply | tee "$workdir/bootstrap-apply.log"
}
run_step "step 3 (bootstrap_repo_settings.py)" step3_settings_baseline
for env in "${envs[@]}"; do
  # report() prints `  {action:<9} {target} — {summary}` (bootstrap_repo_settings.py:1746).
  grep -Eq "^[[:space:]]*(CREATE|UPDATE|UNCHANGED)[[:space:]]+environment ${env}[[:space:]]" "$workdir/bootstrap-apply.log" \
    || die "$EXIT_STEP" "the applied plan does not show environment $env; do not set secrets until it does (upstream quickstart step 3)"
done

log "[5] FERRUM_GATEWAY_URL per environment (stdin, never argv)"
for env in "${envs[@]}"; do
  printf '%s' "$(url_for "$env")" | gh secret set FERRUM_GATEWAY_URL --repo "$slug" --env "$env" \
    || step_fail "gh secret set FERRUM_GATEWAY_URL --env $env"
done

log "[4] configuration branch and pull request"
step4_configuration_pr() {
  cd "$tree"
  git switch --quiet -c "$CONFIG_BRANCH"
  write_layout "$tree"
  git add .gitforgeops/config.yaml overlays
  git commit --quiet -m "Configure GitForgeOps environments"
  git push --quiet -u origin "$CONFIG_BRANCH"
  gh pr create --repo "$slug" --base main --head "$CONFIG_BRANCH" \
    --title "Configure GitForgeOps environments" \
    --body "Generated by Ferrum Bastion gitops/gitforgeops/bootstrap.sh. Merge only after every environment secret in step 5 is set: merging starts apply-on-merge.yml."
}
run_step "step 4 (configuration pull request)" step4_configuration_pr

log "done. Still manual: step 2 App installation on $slug, the step 5 secrets other than FERRUM_GATEWAY_URL,"
log "the organization trusted-workflows ruleset, then merge the configuration pull request."
