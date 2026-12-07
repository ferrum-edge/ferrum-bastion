#!/usr/bin/env bash
# Render the Edge user data with terraform/modules/common/edge-cloud-init (the same module the
# Terraform fleets use) and write a deployable copy of edge-single-instance.yaml.
#
# Usage: cloud-native/aws/render.sh <edge.tfvars> <output.yaml>
#
# <edge.tfvars> holds edge-cloud-init inputs (see edge.tfvars.example). It runs `tofu init` and
# `tofu console` on a provider-less root: no cloud calls, no credentials, no state. The output
# contains setting names and secret *references* only; edge-cloud-init refuses secret values.
# Environment: TOFU (default: tofu).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../.." && pwd)"
tofu_bin="${TOFU:-tofu}"
template="$here/edge-single-instance.yaml"
placeholder="__FERRUM_EDGE_USER_DATA__"

fail() { printf 'render.sh: %s\n' "$*" >&2; exit 1; }

[[ $# -eq 2 ]] || fail "usage: $0 <edge.tfvars> <output.yaml>"
tfvars="$1"
out="$2"
[[ -f "$tfvars" ]] || fail "$tfvars not found"
[[ "$out" != "$template" ]] || fail "refusing to overwrite the template"
command -v "$tofu_bin" >/dev/null 2>&1 || fail "$tofu_bin is required"
[[ "$(grep -c "$placeholder" "$template")" == "1" ]] || fail "placeholder missing from $template"

work="$(mktemp -d "${TMPDIR:-/tmp}/bastion-cfn-render.XXXXXX")"
trap 'rm -rf "$work"' EXIT

cp -R "$repo_root/terraform/modules/common/edge-cloud-init" "$work/edge-cloud-init"
{
  printf 'module "edge" {\n  source = "./edge-cloud-init"\n\n'
  cat "$tfvars"
  printf '\n}\n'
} >"$work/main.tf"

console() {
  # console <expression>: evaluate against the wrapper root; module preconditions apply.
  # tofu console can exit 0 after printing diagnostics, so any "Error:" on stderr is a failure.
  # edge-cloud-init error messages list setting names only (a secret value in env is not echoed).
  local result
  if ! result="$(cd "$work" && printf '%s\n' "$1" | TF_DATA_DIR="$work/.terraform" "$tofu_bin" console -no-color 2>"$work/console.err")" ||
    grep -q 'Error:' "$work/console.err"; then
    cat "$work/console.err" >&2
    return 1
  fi
  printf '%s' "$result"
}

(cd "$work" && TF_DATA_DIR="$work/.terraform" "$tofu_bin" init -backend=false -input=false -no-color >"$work/init.log" 2>&1) ||
  { cat "$work/init.log" >&2; fail "tofu init failed"; }

missing="$(console 'jsonencode(module.edge.missing_required_settings)')" || fail "edge-cloud-init rejected the inputs"
[[ "$missing" == '"[]"' ]] || fail "required settings missing for this mode: $missing"

user_data="$(console 'module.edge.user_data_base64gzip')" || fail "edge-cloud-init rejected the inputs"
user_data="${user_data#\"}"
user_data="${user_data%\"}"
[[ "$user_data" =~ ^[A-Za-z0-9+/]+=*$ ]] || fail "unexpected user data output"
# EC2 accepts at most 16 KiB of user data before base64 encoding.
((${#user_data} <= 21844)) || fail "user data exceeds the EC2 16 KiB limit (${#user_data} base64 chars)"

# The stack's listener parameters are pinned to what the user data makes Edge bind, so the security
# group always opens the ports Edge listens on (and advertises in Alt-Svc for HTTP/3).
http_port="$(console 'module.edge.listener_ports.FERRUM_PROXY_HTTP_PORT')" || fail "edge-cloud-init rejected the inputs"
https_port="$(console 'module.edge.listener_ports.FERRUM_PROXY_HTTPS_PORT')" || fail "edge-cloud-init rejected the inputs"
http3="$(console 'strcontains(base64decode(one([for f in yamldecode(module.edge.user_data).write_files : f.content if f.path == "/etc/ferrum/ferrum-edge.env"])), "FERRUM_ENABLE_HTTP3=\"true\"")')" ||
  fail "edge-cloud-init rejected the inputs"
[[ "$http_port" =~ ^[0-9]+$ && "$https_port" =~ ^[0-9]+$ ]] || fail "unexpected listener port output"
[[ "$http3" == "true" || "$http3" == "false" ]] || fail "unexpected HTTP/3 output"
[[ "$http_port" != "0" || "$https_port" != "0" ]] || fail "both proxy listeners are disabled (port 0)"

{
  printf '# Rendered by cloud-native/aws/render.sh from %s; do not edit.\n' "$(basename "$tfvars")"
  sed -e "s|$placeholder|$user_data|" \
    -e "s|^\(    Default: \)[0-9]* # render:http_port\$|\1$http_port # rendered|" \
    -e "s|^\(    AllowedValues: \)\[[0-9]*\] # render:http_port\$|\1[$http_port] # rendered|" \
    -e "s|^\(    Default: \)[0-9]* # render:https_port\$|\1$https_port # rendered|" \
    -e "s|^\(    AllowedValues: \)\[[0-9]*\] # render:https_port\$|\1[$https_port] # rendered|" \
    -e "s|^\(    Default: \)\"[a-z]*\" # render:http3\$|\1\"$http3\" # rendered|" \
    -e "s|^\(    AllowedValues: \)\[.*\] # render:http3\$|\1[\"$http3\"] # rendered|" \
    "$template"
} >"$out"
grep -q "$placeholder" "$out" && fail "placeholder not replaced"
[[ "$(grep -c ' # rendered$' "$out")" == "6" ]] || fail "listener parameters were not pinned"
printf 'render.sh: wrote %s (user data: %d base64 chars, gzip; ports http=%s https=%s, http3=%s)\n' \
  "$out" "${#user_data}" "$http_port" "$https_port" "$http3" >&2
