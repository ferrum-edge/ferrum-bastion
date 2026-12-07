#!/usr/bin/env bash
# Render the Edge custom data for main.bicep with terraform/modules/common/edge-cloud-init (the
# same module the Terraform fleets use) plus the Azure host additions of the VMSS fleet module.
#
# Usage: cloud-native/azure/render.sh <edge.tfvars> <customdata.parameters.json>
#
# Runs `tofu init` and `tofu console` on the provider-less root in render/: no cloud calls, no
# credentials, no state. The output is an ARM parameters file holding only `customData`, which
# contains setting names and Key Vault secret NAMES, never secret values.
# Environment: TOFU (default: tofu).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../.." && pwd)"
tofu_bin="${TOFU:-tofu}"

fail() { printf 'render.sh: %s\n' "$*" >&2; exit 1; }

[[ $# -eq 2 ]] || fail "usage: $0 <edge.tfvars> <customdata.parameters.json>"
tfvars="$1"
out="$2"
[[ -f "$tfvars" ]] || fail "$tfvars not found"
command -v "$tofu_bin" >/dev/null 2>&1 || fail "$tofu_bin is required"
tfvars_abs="$(cd "$(dirname "$tfvars")" && pwd)/$(basename "$tfvars")"

work="$(mktemp -d "${TMPDIR:-/tmp}/bastion-azure-render.XXXXXX")"
trap 'rm -rf "$work"' EXIT
cp "$here/render/main.tf" "$work/main.tf"
cp -R "$repo_root/terraform/modules/common/edge-cloud-init" "$work/edge-cloud-init"
cp -R "$repo_root/terraform/modules/azure/edge-vmss-fleet/files" "$work/files"

console() {
  # tofu console can exit 0 after printing diagnostics, so any "Error:" on stderr is a failure.
  # Diagnostics name settings, never their values.
  local result
  if ! result="$(cd "$work" && printf '%s\n' "$1" | TF_DATA_DIR="$work/.terraform" "$tofu_bin" console -no-color -var-file="$tfvars_abs" 2>"$work/console.err")" ||
    grep -q 'Error:' "$work/console.err"; then
    cat "$work/console.err" >&2
    return 1
  fi
  printf '%s' "$result"
}

(cd "$work" && TF_DATA_DIR="$work/.terraform" "$tofu_bin" init -backend=false -input=false -no-color >"$work/init.log" 2>&1) ||
  { cat "$work/init.log" >&2; fail "tofu init failed"; }

problems="$(console 'jsonencode(local.problems)')" || fail "the inputs were rejected"
[[ "$problems" == '"[]"' ]] || fail "missing or invalid settings for this mode: $problems"

custom_data="$(console 'local.custom_data_base64')" || fail "the inputs were rejected"
custom_data="${custom_data#\"}"
custom_data="${custom_data%\"}"
[[ "$custom_data" =~ ^[A-Za-z0-9+/]+=*$ ]] || fail "unexpected custom data output"
# Azure accepts at most 64 KiB of custom data before base64 encoding.
((${#custom_data} <= 87380)) || fail "custom data exceeds the Azure 64 KiB limit (${#custom_data} base64 chars)"

umask 022
schema_url="https://schema.management.azure.com/schemas/2019-04-01/deploymentParameters.json#"
printf '{\n  "%sschema": "%s",\n  "contentVersion": "1.0.0.0",\n  "parameters": {\n    "customData": { "value": "%s" }\n  }\n}\n' \
  '$' "$schema_url" "$custom_data" >"$out"
printf 'render.sh: wrote %s (custom data: %d base64 chars)\n' "$out" "${#custom_data}" >&2
