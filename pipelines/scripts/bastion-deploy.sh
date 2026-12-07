#!/usr/bin/env bash
# Deploy exactly the plan that was approved, then verify.
#
#   bastion-deploy.sh <approved plan.json>
#
# Re-plans with the same lock and refuses to deploy if the plan differs from the approved one
# (the environment changed between approval and deploy). Fails closed: a CLI whose plan output is not
# deterministic for unchanged inputs also stops here, and a human must re-approve a fresh plan.
# Environment: BASTION_ENV (required), STACK_DIR (default .).
set -euo pipefail

approved="${1:?usage: bastion-deploy.sh <approved plan.json>}"
env_name="${BASTION_ENV:?BASTION_ENV must name the stack environment}"
[[ "$env_name" =~ ^[a-z]([a-z0-9-]{0,38}[a-z0-9])?$ ]] || { echo "BASTION_ENV is not a valid environment name" >&2; exit 1; }
case "$approved" in /*) ;; *) approved="$PWD/$approved" ;; esac
[[ -f "$approved" ]] || { echo "approved plan $approved not found" >&2; exit 1; }

cd "${STACK_DIR:-.}"
current="$(mktemp)"
trap 'rm -f "$current"' EXIT

ferrum-bastion lock --check
ferrum-bastion plan --env "$env_name" -o json > "$current"
if ! cmp -s <(jq -S . "$approved") <(jq -S . "$current"); then
  echo "The plan changed since it was approved; refusing to deploy. Differences:" >&2
  diff <(jq -S . "$approved") <(jq -S . "$current") >&2 || true
  exit 1
fi

# Non-interactive confirmation flags, if the pinned CLI requires one for CI, belong here.
ferrum-bastion deploy --env "$env_name"
ferrum-bastion verify --env "$env_name"
