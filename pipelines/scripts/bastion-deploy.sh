#!/usr/bin/env bash
# Deploy exactly the plan that was approved, then verify.
#
#   bastion-deploy.sh <approved plan.json>
#
# Re-plans with the same lock and refuses to deploy if the plan differs from the approved one
# (the environment changed between approval and deploy). Fails closed: a CLI whose plan output is not
# deterministic for unchanged inputs also stops here, and a human must re-approve a fresh plan.
# Environment: BASTION_ENV (required), STACK_DIR (default .), BASTION_STATE_DIR (optional --state-dir).
set -euo pipefail

approved="${1:?usage: bastion-deploy.sh <approved plan.json>}"
env_name="${BASTION_ENV:?BASTION_ENV must name the stack environment}"
[[ "$env_name" =~ ^[a-z]([a-z0-9-]{0,38}[a-z0-9])?$ ]] || { echo "BASTION_ENV is not a valid environment name" >&2; exit 1; }
case "$approved" in /*) ;; *) approved="$PWD/$approved" ;; esac
[[ -f "$approved" ]] || { echo "approved plan $approved not found" >&2; exit 1; }

state_args=()
if [[ -n "${BASTION_STATE_DIR:-}" ]]; then
  state_args=(--state-dir "$BASTION_STATE_DIR")
fi

cd "${STACK_DIR:-.}"
current="$(mktemp)"
approved_norm="$(mktemp)"
current_norm="$(mktemp)"
trap 'rm -f "$current" "$approved_norm" "$current_norm"' EXIT

ferrum-bastion ${state_args[@]+"${state_args[@]}"} lock --check
ferrum-bastion ${state_args[@]+"${state_args[@]}"} plan --env "$env_name" -o json > "$current"
command -v jq >/dev/null 2>&1 || { echo "jq is required to verify the approved plan" >&2; exit 1; }
jq -S . "$approved" > "$approved_norm"
jq -S . "$current" > "$current_norm"
if [[ ! -s "$approved_norm" || ! -s "$current_norm" ]]; then
  echo "plan normalization produced empty output; refusing to deploy" >&2
  exit 1
fi
if ! cmp -s "$approved_norm" "$current_norm"; then
  echo "The plan changed since it was approved; refusing to deploy. Differences:" >&2
  diff "$approved_norm" "$current_norm" >&2 || true
  exit 1
fi

# CI runs without a terminal, so a protected environment needs --confirm <env>. The human
# confirmation is the CI platform's approval of this job, and the comparison above guarantees it
# covers exactly this plan. Maintenance windows are still enforced (exit 5 outside the window):
# never add --ignore-maintenance-window, --update-lock or --force-unlock here.
ferrum-bastion ${state_args[@]+"${state_args[@]}"} deploy --env "$env_name" --confirm "$env_name" --non-interactive
ferrum-bastion ${state_args[@]+"${state_args[@]}"} verify --env "$env_name" --non-interactive
