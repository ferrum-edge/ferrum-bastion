#!/usr/bin/env bash
# Offline checks for the AWS and common OpenTofu code. No cloud credentials, no cloud resources,
# never `apply`: every test uses a mocked aws provider (mock_provider) or plan-time evaluation.
#
# Steps:
#    1. tofu fmt -check
#    2. tofu init -backend=false + tofu validate for edge-cloud-init, every AWS module and blueprint
#    3. tofu test in tests/terraform/common and tests/terraform/aws (mocked provider)
#   3b. the blueprint plans and applies (mocked provider) with the rendered inputs of
#       examples/aws-vm-fleet (the CLI golden of its identical fixture)
#    4. the unit embedded by edge-cloud-init is byte-identical to vm/systemd/ferrum-edge.service
#    5. static guards: no secret values or passwords can reach Terraform state
#    6. shellcheck of the rendered install script, this script and cloud-native/aws/*.sh
#    7. checkov (repo .checkov.yaml) and trivy config; suppressions are inline and justified
#    8. cfn-lint of cloud-native/aws/*.yaml
#
# Everything runs in a temporary copy, so no .terraform/ or lock files land in the checkout.
# Provider downloads come from the OpenTofu registry (network needed on the first run).
#
# Environment:
#   TOFU                        OpenTofu binary (default: tofu)
#   TF_PLUGIN_CACHE_DIR         provider cache to reuse between runs (default: inside the work dir)
#   BASTION_TF_ALLOW_SKIP=1     treat a missing shellcheck/checkov/trivy/cfn-lint as a skip instead
#                               of a failure (skips are always listed in the summary)
#   BASTION_TF_KEEP=1           keep the work directory
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../../.." && pwd)"
tofu_bin="${TOFU:-tofu}"

log() { printf '[tf-aws] %s\n' "$*" >&2; }
fail() { log "FAIL: $*"; exit 1; }

command -v "$tofu_bin" >/dev/null 2>&1 || fail "$tofu_bin is required"
command -v base64 >/dev/null 2>&1 || fail "base64 is required"

# Defence in depth: nothing here may reach a real AWS account.
unset AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN AWS_PROFILE AWS_DEFAULT_PROFILE \
  AWS_WEB_IDENTITY_TOKEN_FILE AWS_ROLE_ARN AWS_CONTAINER_CREDENTIALS_FULL_URI \
  AWS_CONTAINER_CREDENTIALS_RELATIVE_URI TF_WORKSPACE
export AWS_EC2_METADATA_DISABLED=true AWS_CONFIG_FILE=/dev/null AWS_SHARED_CREDENTIALS_FILE=/dev/null
export TF_IN_AUTOMATION=1 TF_INPUT=0 CHECKPOINT_DISABLE=1

work="$(mktemp -d "${TMPDIR:-/tmp}/bastion-tf-aws.XXXXXX")"
cleanup() {
  if [[ "${BASTION_TF_KEEP:-0}" == "1" ]]; then log "work dir kept: $work"; else rm -rf "$work"; fi
}
trap cleanup EXIT

export TF_PLUGIN_CACHE_DIR="${TF_PLUGIN_CACHE_DIR:-$work/plugin-cache}"
mkdir -p "$TF_PLUGIN_CACHE_DIR"

copy="$work/repo"
mkdir -p "$copy/vm" "$copy/tests"
cp -R "$repo_root/terraform" "$copy/terraform"
cp -R "$repo_root/vm/systemd" "$copy/vm/systemd"
cp -R "$repo_root/tests/terraform" "$copy/tests/terraform"
find "$copy" -type d -name .terraform -prune -exec rm -rf {} +

skipped=()
need_tool() {
  # need_tool <name>: 0 when present; otherwise fail, or record a skip with BASTION_TF_ALLOW_SKIP=1.
  if command -v "$1" >/dev/null 2>&1; then return 0; fi
  if [[ "${BASTION_TF_ALLOW_SKIP:-0}" == "1" ]]; then
    skipped+=("$1 (not installed)")
    log "SKIP: $1 not installed"
    return 1
  fi
  fail "$1 is required (set BASTION_TF_ALLOW_SKIP=1 to skip it explicitly)"
}

roots=(terraform/modules/common/edge-cloud-init)
for d in "$copy"/terraform/modules/aws/*/ "$copy"/terraform/blueprints/aws-*/; do
  roots+=("${d#"$copy"/}")
done
roots=("${roots[@]%/}")

# 1. formatting -------------------------------------------------------------------------------
log "tofu fmt -check"
(cd "$copy" && "$tofu_bin" fmt -check -recursive -no-color terraform/modules/common terraform/modules/aws \
  terraform/blueprints/aws-vm-fleet terraform/blueprints/aws-rds-postgres tests/terraform/common tests/terraform/aws) ||
  fail "tofu fmt -check (run: tofu fmt -recursive <path>)"

# 2. init + validate --------------------------------------------------------------------------
for root in "${roots[@]}"; do
  log "tofu validate $root"
  (
    cd "$copy/$root"
    "$tofu_bin" init -backend=false -input=false -no-color >"$work/init.log" 2>&1 ||
      { cat "$work/init.log" >&2; exit 1; }
    "$tofu_bin" validate -no-color
  ) || fail "validate $root"
done

# 3. tofu test (mocked aws provider) ----------------------------------------------------------
for suite in tests/terraform/common tests/terraform/aws; do
  log "tofu test $suite"
  (
    cd "$copy/$suite"
    "$tofu_bin" init -backend=false -input=false -no-color >"$work/init.log" 2>&1 ||
      { cat "$work/init.log" >&2; exit 1; }
    "$tofu_bin" test -no-color
  ) || fail "tofu test $suite"
done

# 3b. the shipped example's rendered inputs plan and apply (mocked aws provider) -----------------
# cli/tests/fixtures/aws-vm-fleet, whose render is the golden tfvars below, is a copy of examples/aws-vm-fleet.
# Only the suite may differ: the example follows the current suite, the CLI fixtures stay on a fixed one. So
# this runs the blueprint with the inputs a user of the example gets, apart from the pinned Edge version,
# including the blueprint defaults the suites above override (enable_https_listener = true).
log "examples/aws-vm-fleet: rendered inputs plan and apply"
without_suite() { sed -E 's/^(  suite: )"[0-9.]+"$/\1"<suite>"/' "$1"; }
for f in ferrum-stack.yaml gateway/resources.yaml; do
  diff <(without_suite "$repo_root/examples/aws-vm-fleet/$f") \
    <(without_suite "$repo_root/cli/tests/fixtures/aws-vm-fleet/$f") ||
    fail "examples/aws-vm-fleet/$f differs from cli/tests/fixtures/aws-vm-fleet/$f (only the suite may differ)"
done
(
  bp="$copy/terraform/blueprints/aws-vm-fleet"
  cp "$repo_root/cli/tests/golden/aws-vm-fleet/staging/eu-west-1/infrastructure/blueprints/aws-vm-fleet/bastion.auto.tfvars.json" "$bp/"
  mkdir -p "$bp/tests"
  awk '/^variables \{/{exit} {print}' "$copy/tests/terraform/aws/blueprints.tftest.hcl" >"$bp/tests/example.tftest.hcl"
  printf '%s\n' 'run "example_plan" {' '  command = plan' '}' '' 'run "example_apply" {' '  command = apply' '}' \
    >>"$bp/tests/example.tftest.hcl"
  cd "$bp"
  "$tofu_bin" test -no-color
) || fail "examples/aws-vm-fleet: the rendered inputs do not plan and apply"

# 4. canonical unit ---------------------------------------------------------------------------
log "unit copy is byte-identical to vm/systemd/ferrum-edge.service"
cmp "$repo_root/vm/systemd/ferrum-edge.service" \
  "$repo_root/terraform/modules/common/edge-cloud-init/files/ferrum-edge.service" ||
  fail "terraform/modules/common/edge-cloud-init/files/ferrum-edge.service drifted; copy vm/systemd/ferrum-edge.service"

# 5. static guards: secrets are references, never values in state (ADR-0006) -------------------
log "static guards"
guard_paths=("$repo_root/terraform/modules/common" "$repo_root/terraform/modules/aws"
  "$repo_root/terraform/blueprints/aws-vm-fleet" "$repo_root/terraform/blueprints/aws-rds-postgres")
if grep -rEn --include='*.tf' '^[[:space:]]*resource[[:space:]]+"(aws_secretsmanager_secret_version|aws_ssm_parameter|random_password|tls_private_key)"' "${guard_paths[@]}"; then
  fail "a resource above would put a secret value into Terraform state"
fi
if grep -rEn --include='*.tf' '^[[:space:]]*(password|master_password|master_user_password|secret_string)[[:space:]]*=' "${guard_paths[@]}"; then
  fail "a password/secret attribute above would put a secret value into Terraform state"
fi
grep -Eq '^[[:space:]]*manage_master_user_password[[:space:]]*=[[:space:]]*true' \
  "$repo_root/terraform/modules/aws/rds-postgres/main.tf" ||
  fail "rds-postgres must use manage_master_user_password = true"

# 6. shellcheck -------------------------------------------------------------------------------
if need_tool shellcheck; then
  log "shellcheck rendered install script"
  tpl="$copy/terraform/modules/common/edge-cloud-init/templates/ferrum-edge-install.sh.tftpl"
  mkdir -p "$work/render"
  expr="base64encode(templatefile(\"$tpl\", { version = \"1.4.0\", url_base = \"https://github.com/ferrum-edge/ferrum-edge/releases/download/v1.4.0/\", sha256_x86_64 = \"$(printf '0%.0s' {1..64})\", sha256_aarch64 = \"\" }))"
  rendered_b64="$(cd "$work/render" && printf '%s\n' "$expr" | "$tofu_bin" console -no-color)"
  rendered_b64="${rendered_b64#\"}"
  rendered_b64="${rendered_b64%\"}"
  printf '%s' "$rendered_b64" | base64 --decode >"$work/render/ferrum-edge-install.sh"
  [[ -s "$work/render/ferrum-edge-install.sh" ]] || fail "install script did not render"
  shellcheck -s bash "$work/render/ferrum-edge-install.sh" || fail "shellcheck rendered install script"
  shell_files=("$here/run.sh")
  for f in "$repo_root"/cloud-native/aws/*.sh; do [[ -e "$f" ]] && shell_files+=("$f"); done
  shellcheck "${shell_files[@]}" || fail "shellcheck"
fi

# 7. IaC scanners -----------------------------------------------------------------------------
scan_paths=(terraform/modules/common terraform/modules/aws terraform/blueprints/aws-vm-fleet terraform/blueprints/aws-rds-postgres)
if need_tool checkov; then
  for p in "${scan_paths[@]}"; do
    log "checkov $p"
    (cd "$repo_root" && checkov --config-file .checkov.yaml --framework terraform -d "$p") || fail "checkov $p"
  done
fi
if need_tool trivy; then
  for p in "${scan_paths[@]}"; do
    log "trivy config $p"
    (cd "$repo_root" && trivy config --quiet --exit-code 1 --severity LOW,MEDIUM,HIGH,CRITICAL "$p") ||
      fail "trivy config $p"
  done
fi

# 8. CloudFormation ---------------------------------------------------------------------------
cfn_templates=()
for f in "$repo_root"/cloud-native/aws/*.yaml; do [[ -e "$f" ]] && cfn_templates+=("$f"); done
if ((${#cfn_templates[@]} > 0)); then
  log "render.sh: example renders; a secret value in env is refused"
  "$repo_root/cloud-native/aws/render.sh" "$repo_root/cloud-native/aws/edge.tfvars.example" \
    "$work/edge-single-instance.rendered.yaml" || fail "render.sh with edge.tfvars.example"
  { cat "$repo_root/cloud-native/aws/edge.tfvars.example"; printf '\nenv = { FERRUM_DB_URL = "postgres://u:p@h/db" }\n'; } |
    sed -e '/^env = {$/,/^}$/d' >"$work/bad.tfvars"
  if "$repo_root/cloud-native/aws/render.sh" "$work/bad.tfvars" "$work/bad.yaml" 2>"$work/bad.log"; then
    fail "render.sh accepted a secret value in env"
  fi
  if need_tool cfn-lint; then
    log "cfn-lint cloud-native/aws (template and rendered copy)"
    cfn-lint "${cfn_templates[@]}" "$work/edge-single-instance.rendered.yaml" || fail "cfn-lint"
  fi
fi

if ((${#skipped[@]} > 0)); then
  log "PASSED with explicit skips: ${skipped[*]}"
else
  log "PASSED (all steps ran)"
fi
