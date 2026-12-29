#!/usr/bin/env bash
# Tests for gitops/gitforgeops/bootstrap.sh. Nothing here may create a repository or change GitHub settings:
# the dry-run cases run the real script, and T8 runs --execute only with a PATH that holds stubs instead of
# gh, git, docker, python3 and tar (no real networked tool is reachable), to check step-failure handling.
#
#   gitops/gitforgeops/tests/run.sh --gfo-checkout <ferrum-edge-git-forge-ops checkout at GFO_TAG below>
#
# Needs: docker with the pinned GitForgeOps image (catalog digest), git, tar. Optional: PYTHON_YAML (an
# interpreter with PyYAML, for the --stack cases) and PYTHON_JSONSCHEMA (jsonschema + PyYAML, to check the
# fixtures against schemas/ferrum-stack.v1alpha1.schema.json).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../../.." && pwd)"
bootstrap="$repo_root/gitops/gitforgeops/bootstrap.sh"
readonly GFO_TAG="v1.5.0"
readonly GFO_SHA="ba2233bb1cd99e78f045eb97510354894c8c8257"
readonly GFO_IMAGE="docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:213546cc1280539a9132c2318e1f20e1a390cb0ad3743fed12f4cf9d371e9428"

checkout=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --gfo-checkout) checkout="$2"; shift 2 ;;
    *) echo "usage: run.sh --gfo-checkout DIR" >&2; exit 2 ;;
  esac
done
[ -f "$checkout/.github/scripts/bootstrap_repo_settings.py" ] || { echo "run.sh: --gfo-checkout must be a GitForgeOps checkout" >&2; exit 2; }
[ "$(git -C "$checkout" rev-parse HEAD)" = "$GFO_SHA" ] || { echo "run.sh: checkout is not at $GFO_SHA ($GFO_TAG)" >&2; exit 2; }

# Docker Desktop shares the repository volume but not /private/tmp: keep mounted files under .work/.
work="$here/.work"
rm -rf "$work"
mkdir -p "$work"
results="$work/results.txt"
: >"$results"
failures=0

record() { printf '%s\n' "$*" | tee -a "$results"; }
check() { # check NAME EXPECTED GOT
  if [ "$2" = "$3" ]; then record "PASS $1 (expected $2, got $3)"; else record "FAIL $1 (expected $2, got $3)"; failures=$((failures + 1)); fi
}
expect_true() { # expect_true NAME CMD...
  local name="$1"; shift
  if "$@"; then record "PASS $name"; else record "FAIL $name"; failures=$((failures + 1)); fi
}
run_bs() { # run_bs LABEL ARGS... ; sets rc, output in $work/LABEL.out / .err
  local label="$1"; shift
  set +e
  "$bootstrap" "$@" >"$work/$label.out" 2>"$work/$label.err"
  rc=$?
  set -e
}
has() { grep -qF -- "$2" "$work/$1.out"; }
has_err() { grep -qF -- "$2" "$work/$1.err"; }

record "bootstrap.sh tests (dry run, plus --execute with stubbed tools), $(date -u +%Y-%m-%dT%H:%M:%SZ)"
record "docker: $(docker version --format '{{.Server.Version}} {{.Server.Os}}/{{.Server.Arch}}')"
docker image inspect "$GFO_IMAGE" >/dev/null 2>&1 || docker pull --quiet "$GFO_IMAGE" >/dev/null
record "gitforgeops image: $GFO_IMAGE ($(docker run --rm --network none "$GFO_IMAGE" version 2>/dev/null | head -n 1))"

# --- T1: dry run makes no external call ------------------------------------------------------------------
# PATH holds only the coreutils the script needs plus stubs for every networked tool; a stub that runs logs it.
box="$work/toolbox"
mkdir -p "$box"
for tool in bash sed grep tr sort paste find head cat dirname mkdir id printf env; do
  path="$(command -v "$tool")" && ln -s "$path" "$box/$tool"
done
for tool in gh git docker curl wget python3 tar ssh; do
  printf '#!/bin/sh\necho "%s $*" >>"%s/calls.log"\nexit 99\n' "$tool" "$work" >"$box/$tool"
  chmod +x "$box/$tool"
done
set +e
PATH="$box" "$bootstrap" --owner example-org --repo gateway-config --environments staging,production \
  --gateway-url staging=https://admin.staging.example.com:9443 --gateway-url production=https://admin.example.com:9443 \
  --reviewer second-maintainer --state-writer-app-id 123456 >"$work/t1.out" 2>"$work/t1.err"
rc=$?
set -e
check "T1 dry run exits 0" 0 "$rc"
check "T1 dry run invoked no gh/git/docker/curl/python/tar/ssh" 0 "$( [ -f "$work/calls.log" ] && wc -l <"$work/calls.log" | tr -d ' ' || echo 0)"
expect_true "T1 plan: copy at release commit (not gh repo create --template)" has t1 "archive $GFO_SHA | tar -x"
expect_true "T1 plan: tag-to-SHA check" has t1 "rev-parse '$GFO_TAG^{commit}')\" = $GFO_SHA"
expect_true "T1 plan: gh repo create from the copy" has t1 "gh repo create example-org/gateway-config --private --source . --push"
expect_true "T1 plan: bootstrap_repo_settings.py plan" has t1 "bootstrap_repo_settings.py --repo example-org/gateway-config --state-writer-app-id 123456 --environment staging --environment production --reviewer second-maintainer            # plan"
expect_true "T1 plan: bootstrap_repo_settings.py --apply" has t1 "--reviewer second-maintainer --apply"
for name in FERRUM_GATEWAY_URL FERRUM_ADMIN_JWT_SECRET GITFORGEOPS_STATE_APP_PRIVATE_KEY FERRUM_ADMIN_JWT_VIEWER_SECRET FERRUM_GH_PROVISIONER_TOKEN; do
  expect_true "T1 plan: secret name $name for production" has t1 "gh secret set $name --repo example-org/gateway-config --env production"
done
expect_true "T1 plan: SETTINGS_AUDIT_TOKEN in settings-audit" has t1 "gh secret set SETTINGS_AUDIT_TOKEN --repo example-org/gateway-config --env settings-audit"
expect_true "T1 plan: gateway URL via stdin" has t1 "printf '%s' https://admin.example.com:9443 | gh secret set FERRUM_GATEWAY_URL"
expect_true "T1 plan: config ownership shared" has t1 "#         mode: shared"
expect_true "T1 plan: shared explained (Nexus not stated -> assumed)" has t1 "assumed yes, the safe answer"
expect_true "T1 plan: no --body with a secret value" bash -c "! grep -E 'gh secret set [A-Z_]+ .*--body' '$work/t1.out'"

# --- T2: generated config passes the upstream parsers ----------------------------------------------------
run_bs t2 --owner example-org --repo gateway-config --environments staging,production \
  --gateway-url https://admin.example.com:9443 --out "$work/t2-layout" --validate-config
check "T2 dry run with --out --validate-config exits 0" 0 "$rc"
expect_true "T2 gitforgeops envs returned both environments" has_err t2 'gitforgeops envs --format json: ["production","staging"]'
expect_true "T2 gitforgeops validate passed per environment" has_err t2 "configuration validated with $GFO_IMAGE"
check "T2 overlays created" 2 "$(find "$work/t2-layout/overlays" -name .gitkeep | wc -l | tr -d ' ')"
# bootstrap_repo_settings.py reads config.yaml with its own line reader; it must see the same environments.
reader_out="$(cd "$checkout/.github/scripts" && "${PYTHON_YAML:-python3}" -I -c '
import sys; sys.path.insert(0, ".")
import bootstrap_repo_settings as b
text = open(sys.argv[1], encoding="utf-8").read()
print(",".join(b.environment_names_from_config(text)), ",".join(b.unattended_environments_from_config(text)) or "-")
' "$work/t2-layout/.gitforgeops/config.yaml")"
check "T2 upstream bootstrap_repo_settings.py reads the environments" "staging,production -" "$reader_out"

# --- T3: generated config against the full template tree at the release commit ---------------------------
mkdir -p "$work/t3-tree"
git -C "$checkout" archive "$GFO_SHA" | tar -x -C "$work/t3-tree"
cp "$work/t2-layout/.gitforgeops/config.yaml" "$work/t3-tree/.gitforgeops/config.yaml"
dock=(docker run --rm --network none --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges
      --user "$(id -u):$(id -g)" -v "$work/t3-tree:/repo:ro" -w /repo "$GFO_IMAGE")
for env in staging production; do
  set +e; "${dock[@]}" --env "$env" validate >"$work/t3-$env.log" 2>&1; rc=$?; set -e
  check "T3 template tree + generated config: gitforgeops --env $env validate" 0 "$rc"
done

# --- T4/T5: ownership mode rules (ADR-0005) ---------------------------------------------------------------
run_bs t4 --owner example-org --repo gateway-config --environments production --gateway-url https://admin.example.com \
  --ownership-mode exclusive
check "T4 exclusive with Nexus not ruled out is refused" 3 "$rc"
expect_true "T4 refusal cites ADR-0005" has_err t4 "ADR-0005"
run_bs t5 --owner example-org --repo gateway-config --environments production --gateway-url https://admin.example.com \
  --ownership-mode exclusive --nexus-shares-namespace no --out "$work/t5-layout" --validate-config
check "T5 exclusive with --nexus-shares-namespace no is allowed and validates" 0 "$rc"
expect_true "T5 exclusive config lists its namespace" grep -qF "namespaces: [ferrum]" "$work/t5-layout/.gitforgeops/config.yaml"
run_bs t5b --owner example-org --repo gateway-config --environments production --gateway-url https://admin.example.com \
  --ownership-mode exclusive --nexus-shares-namespace yes
check "T5b exclusive with --nexus-shares-namespace yes is refused" 3 "$rc"

# --- T6: --stack ------------------------------------------------------------------------------------------
if [ -n "${PYTHON_YAML:-}" ]; then
  fx="$here/fixtures"
  export BASTION_PYTHON="$PYTHON_YAML"
  run_bs t6 --stack "$fx/stack-api-management.yaml" --gateway-url https://admin.acme.example:9443 \
    --out "$work/t6-layout" --validate-config
  check "T6 api-management stack (Nexus from profile defaults): plan + validate" 0 "$rc"
  expect_true "T6 owner/repo/environments taken from the stack" has t6 "# environments:  staging production"
  expect_true "T6 repository from the stack" has t6 "gh repo create acme-platform/acme-gateway-config --private"
  expect_true "T6 shared because of Nexus (profile default)" has t6 "Nexus enabled=true (profile:api-management)"
  run_bs t6b --stack "$fx/stack-apim-exclusive.yaml" --gateway-url https://admin.acme.example:9443
  check "T6b stack with Nexus + ownershipMode exclusive is refused" 3 "$rc"
  run_bs t6c --stack "$fx/stack-gateway-env-nexus.yaml" --gateway-url https://admin.acme.example:9443 \
    --ownership-mode exclusive
  check "T6c Nexus enabled by one environment's overrides still forces shared" 3 "$rc"
  expect_true "T6c reason names the overriding environment" has_err t6c "environments.dev.overrides"
  run_bs t6d --stack "$fx/stack-gateway.yaml" --gateway-url https://admin.acme.example:9443
  check "T6d gateway profile without Nexus: shared by default" 0 "$rc"
  expect_true "T6d reason records Nexus disabled" has t6d "Nexus enabled=false"
  run_bs t6e --stack "$fx/stack-gateway.yaml" --owner someone-else --gateway-url https://admin.acme.example:9443
  check "T6e a flag contradicting the stack is refused" 2 "$rc"
  sed 's/^  suite: .*/  suite: 2026.12.1/' "$fx/stack-gateway.yaml" >"$work/stack-old-suite.yaml"
  run_bs t6f --stack "$work/stack-old-suite.yaml" --gateway-url https://admin.acme.example:9443 --out "$work/t6f-layout"
  check "T6f a stack whose suite pins another GitForgeOps release is refused" 3 "$rc"
  expect_true "T6f refusal names both releases" has_err t6f "suite 2026.12.1, which pins GitForgeOps 1.4.0; this script sets up $GFO_TAG"
  expect_true "T6f nothing was written" test ! -e "$work/t6f-layout"
  run_bs t6g --stack "$fx/stack-gateway-namespace.yaml" --gateway-url https://admin.acme.example:9443 \
    --out "$work/t6g-layout" --validate-config
  check "T6g stack with its own Edge namespace, exclusive: plan + validate" 0 "$rc"
  expect_true "T6g exclusive config lists the stack's namespace" \
    grep -qF "namespaces: [team-a]" "$work/t6g-layout/.gitforgeops/config.yaml"
  run_bs t6h --stack "$fx/stack-gateway-namespace.yaml" --gateway-url https://admin.acme.example:9443 --namespace other
  check "T6h --namespace contradicting the stack is refused" 2 "$rc"
  run_bs t6i --stack "$fx/stack-gateway-fleet-namespace.yaml" --gateway-url https://admin.acme.example:9443
  check "T6i a fleet whose namespace variable is a number has the stack's namespace" 0 "$rc"
  expect_true "T6i the plan uses the number as a name" has t6i "mkdir -p overlays/prod/123/proxies"
  if [ -n "${PYTHON_JSONSCHEMA:-}" ]; then
    for f in "$fx"/*.yaml; do
      set +e
      "$PYTHON_JSONSCHEMA" -I -c 'import json,sys,yaml,jsonschema
jsonschema.Draft202012Validator(json.load(open(sys.argv[1]))).validate(yaml.safe_load(open(sys.argv[2])))' \
        "$repo_root/schemas/ferrum-stack.v1alpha1.schema.json" "$f"
      rc=$?
      set -e
      check "T6 fixture $(basename "$f") is schema-valid" 0 "$rc"
    done
  fi
  unset BASTION_PYTHON
else
  record "SKIP T6 (--stack): set PYTHON_YAML to an interpreter with PyYAML"
fi

# --- T7: input validation ---------------------------------------------------------------------------------
base=(--owner example-org --repo gateway-config)
bad() { # bad NAME EXPECTED_RC ARGS...
  local name="$1" want="$2"; shift 2
  run_bs bad "$@"
  check "T7 $name" "$want" "$rc"
}
bad "reserved environment 'release' (any case)" 2 "${base[@]}" --environments Release --gateway-url https://a.example
bad "reserved environment 'settings-audit'" 2 "${base[@]}" --environments settings-audit --gateway-url https://a.example
bad "reserved suffix -monitor" 2 "${base[@]}" --environments staging-monitor --gateway-url https://a.example
bad "duplicate environment ignoring case" 2 "${base[@]}" --environments prod,PROD --gateway-url https://a.example
bad "environment name pattern" 2 "${base[@]}" --environments 'pro d' --gateway-url https://a.example
bad "http:// gateway URL" 2 "${base[@]}" --environments prod --gateway-url http://a.example
bad "gateway URL with credentials" 2 "${base[@]}" --environments prod --gateway-url https://user:pw@a.example
bad "gateway URL with query" 2 "${base[@]}" --environments prod --gateway-url 'https://a.example/?x=1'
bad "gateway URL with fragment" 2 "${base[@]}" --environments prod --gateway-url 'https://a.example/#x'
bad "environment without gateway URL" 2 "${base[@]}" --environments prod,staging --gateway-url prod=https://a.example
bad "gateway URL for an undeclared environment" 2 "${base[@]}" --environments prod --gateway-url qa=https://a.example
bad "invalid owner" 2 --owner -bad --repo r --environments prod --gateway-url https://a.example
bad "invalid namespace" 2 "${base[@]}" --environments prod --gateway-url https://a.example --namespace Bad
bad "non-empty --out" 2 "${base[@]}" --environments prod --gateway-url https://a.example --out "$work/t2-layout"
bad "--validate-config without --out" 2 "${base[@]}" --environments prod --gateway-url https://a.example --validate-config
bad "acknowledgement flag without --execute is refused" 3 "${base[@]}" --environments prod --gateway-url https://a.example --i-understand-this-modifies-github
bad "unknown flag" 2 "${base[@]}" --environments prod --gateway-url https://a.example --template

# --- T8: --execute stops at the first failing command of a step (stubbed tools only) ----------------------
# Every networked tool is a stub that logs its argv; FAIL_AT picks the command that fails. A failure in the
# middle of a step must exit 5 before any later settings write, secret, push or pull request.
xbox="$work/xtoolbox"
mkdir -p "$xbox"
for tool in bash sed grep tr sort paste find head cat dirname mkdir id printf env tee wc; do
  path="$(command -v "$tool")" && ln -s "$path" "$xbox/$tool"
done
cat >"$xbox/gh" <<'STUB'
#!/bin/bash
echo "gh $*" >>"$CALLS"
case "$1 $2" in
  "api repos/"*) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
  "auth token") echo stub-token ;;
  "secret set") cat >/dev/null ;;
esac
exit 0
STUB
cat >"$xbox/git" <<STUB
#!/bin/bash
echo "git \$*" >>"\$CALLS"
case "\$1" in
  clone) mkdir -p "\${@: -1}" ;;
  -C) [ "\$3" = rev-parse ] && echo $GFO_SHA ;;
  push) [ "\$FAIL_AT" = push ] && { echo "push rejected" >&2; exit 1; } ;;
  diff) [ "\$FAIL_AT" = diff ] && { echo "fatal: bad index" >&2; exit 128; } ;;
esac
exit 0
STUB
cat >"$xbox/tar" <<'STUB'
#!/bin/bash
cat >/dev/null
exit 0
STUB
cat >"$xbox/docker" <<'STUB'
#!/bin/bash
echo "docker $*" >>"$CALLS"
for a in "$@"; do [ "$a" = envs ] && { echo '["production","staging"]'; exit 0; }; done
exit 0
STUB
cat >"$xbox/python3" <<'STUB'
#!/bin/bash
echo "python3 $*" >>"$CALLS"
case "$*" in
  *"detect-baseline"*) [ "$FAIL_AT" = baseline ] && { echo "could not resolve upstream main" >&2; exit 1; } ;;
  *"bootstrap_repo_settings.py"*"--apply"*)
    echo "  CREATE    environment staging — stub"; echo "  CREATE    environment production — stub" ;;
  *"bootstrap_repo_settings.py"*) [ "$FAIL_AT" = plan ] && { echo "HTTP 503" >&2; exit 1; } ;;
esac
exit 0
STUB
chmod +x "$xbox"/gh "$xbox"/git "$xbox"/tar "$xbox"/docker "$xbox"/python3
run_x() { # run_x LABEL FAIL_AT ; sets rc, argv log in $work/LABEL.calls
  local label="$1"
  : >"$work/$label.calls"
  set +e
  (cd "$work" && PATH="$xbox" CALLS="$work/$label.calls" FAIL_AT="$2" "$bootstrap" --execute \
    --i-understand-this-modifies-github --owner example-org --repo gateway-config \
    --environments staging,production --gateway-url https://admin.example.com:9443 --reviewer octocat \
    --state-writer-app-id 99 --workdir "$work/$label-wd") >"$work/$label.out" 2>"$work/$label.err"
  rc=$?
  set -e
}
called() { grep -qF -- "$2" "$work/$1.calls"; }
run_x t8ok none
check "T8 stubbed --execute control run exits 0" 0 "$rc"
expect_true "T8 control run opens the configuration pull request" called t8ok "gh pr create"
run_x t8baseline baseline
check "T8 failed detect-baseline exits 5" 5 "$rc"
expect_true "T8 failed detect-baseline names step 1" has_err t8baseline "step 1 (repository creation) failed"
expect_true "T8 failed detect-baseline: no settings, secrets or pull request" \
  bash -c "! grep -E 'bootstrap_repo_settings|secret set|pr create|^git push' '$work/t8baseline.calls'"
run_x t8plan plan
check "T8 failed settings plan exits 5" 5 "$rc"
expect_true "T8 failed settings plan names step 3" has_err t8plan "step 3 (bootstrap_repo_settings.py) failed"
expect_true "T8 failed settings plan: no --apply, secrets or pull request" \
  bash -c "! grep -E -- '--apply|secret set|pr create' '$work/t8plan.calls'"
run_x t8diff diff
check "T8 failing staged-baseline check (git diff exit 128) exits 5" 5 "$rc"
expect_true "T8 failing staged-baseline check: no baseline commit, settings or pull request" \
  bash -c "! grep -E 'Record upstream template baseline|bootstrap_repo_settings|pr create' '$work/t8diff.calls'"
run_x t8push push
check "T8 failed configuration branch push exits 5" 5 "$rc"
expect_true "T8 failed configuration branch push: no pull request" bash -c "! grep -F 'gh pr create' '$work/t8push.calls'"
record "failures: $failures"
[ "$failures" -eq 0 ]
