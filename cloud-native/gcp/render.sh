#!/usr/bin/env bash
# Render the Edge user-data for deploy.sh with terraform/modules/common/edge-cloud-init (the same
# module the Terraform fleets use) plus the low-port sysctl of the GCP MIG fleet module.
#
# Usage: cloud-native/gcp/render.sh <edge.tfvars> <user-data.yaml>
#
# Runs `tofu init` and `tofu console` on the provider-less root in render/: no cloud calls, no
# credentials, no state. The output holds setting names and Secret Manager REFERENCES only.
# Environment: TOFU (default: tofu).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$here/../.." && pwd)"
tofu_bin="${TOFU:-tofu}"

fail() { printf 'render.sh: %s\n' "$*" >&2; exit 1; }

[[ $# -eq 2 ]] || fail "usage: $0 <edge.tfvars> <user-data.yaml>"
tfvars="$1"
out="$2"
[[ -f "$tfvars" ]] || fail "$tfvars not found"
command -v "$tofu_bin" >/dev/null 2>&1 || fail "$tofu_bin is required"
tfvars_abs="$(cd "$(dirname "$tfvars")" && pwd)/$(basename "$tfvars")"

work="$(mktemp -d "${TMPDIR:-/tmp}/bastion-gcp-render.XXXXXX")"
trap 'rm -rf "$work"' EXIT
cp "$here/render/main.tf" "$work/main.tf"
cp -R "$repo_root/terraform/modules/common/edge-cloud-init" "$work/edge-cloud-init"

console() {
  # tofu console can exit 0 after printing diagnostics, so any "Error:" on stderr is a failure.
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

missing="$(console 'jsonencode(module.edge.missing_required_settings)')" || fail "the inputs were rejected"
[[ "$missing" == '"[]"' ]] || fail "required settings missing for this mode: $missing"

# base64 keeps the console output on one line; decode locally.
encoded="$(console 'base64encode(local.user_data)')" || fail "the inputs were rejected"
encoded="${encoded#\"}"
encoded="${encoded%\"}"
[[ "$encoded" =~ ^[A-Za-z0-9+/]+=*$ ]] || fail "unexpected user-data output"
umask 022
printf '%s' "$encoded" | base64 -d >"$out" 2>/dev/null || printf '%s' "$encoded" | base64 -D >"$out"
size=$(wc -c <"$out")
# A Compute Engine metadata value holds at most 256 KiB.
((size <= 262144)) || fail "user-data exceeds the 256 KiB metadata limit ($size bytes)"
head -1 "$out" | grep -qx '#cloud-config' || fail "unexpected user-data header"
printf 'render.sh: wrote %s (%d bytes)\n' "$out" "$size" >&2
grants="$(console 'join(" ", formatlist("--secret %s", distinct([for v in values(var.secret_env) : regex("^(projects/[^/]+/secrets/[^/]+)/", v)[0]])))')" ||
  fail "could not list the secrets"
grants="${grants#\"}"
grants="${grants%\"}"
[[ -z "$grants" ]] || printf 'render.sh: pass to deploy.sh: %s\n' "$grants" >&2
