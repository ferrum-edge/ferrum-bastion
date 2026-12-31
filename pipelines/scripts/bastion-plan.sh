#!/usr/bin/env bash
# Validate the stack, require a current lock, and write the plan as JSON.
#
#   bastion-plan.sh <plan.json output path>
#
# Environment: BASTION_ENV (required), STACK_DIR (directory holding ferrum-stack.yaml; default .),
# BASTION_STATE_DIR (optional persistent --state-dir shared with bastion-deploy.sh),
# BASTION_SUMMARY (optional file to append a Markdown summary to; defaults to $GITHUB_STEP_SUMMARY when set).
# Commands follow docs/architecture/render-contract.md (sections 1 and 6) and ADR-0004; check them
# against `ferrum-bastion --help` of the version you pin.
set -euo pipefail

out="${1:?usage: bastion-plan.sh <plan.json output path>}"
env_name="${BASTION_ENV:?BASTION_ENV must name the stack environment}"
[[ "$env_name" =~ ^[a-z]([a-z0-9-]{0,38}[a-z0-9])?$ ]] || { echo "BASTION_ENV is not a valid environment name" >&2; exit 1; }
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac

cd "${STACK_DIR:-.}"
[[ -f ferrum-stack.yaml ]] || { echo "no ferrum-stack.yaml in ${STACK_DIR:-.}" >&2; exit 1; }

state_args=()
if [[ -n "${BASTION_STATE_DIR:-}" ]]; then
  state_args=(--state-dir "$BASTION_STATE_DIR")
fi

ferrum-bastion validate
# The lock changes only through `ferrum-bastion lock`, reviewed like code (ADR-0004).
ferrum-bastion lock --check
ferrum-bastion ${state_args[@]+"${state_args[@]}"} plan --env "$env_name" -o json > "$out"

summary="${BASTION_SUMMARY:-${GITHUB_STEP_SUMMARY:-}}"
if [[ -n "$summary" ]]; then
  {
    echo "### ferrum-bastion plan: \`$env_name\`"
    echo
    echo "| step | target | action | ownership | destructive |"
    echo "|---|---|---|---|---|"
    jq -r '.steps[] | "| \(.id) | \(.target) | \(.action) | \(.ownership) | \(.destructive) |"' "$out"
  } >> "$summary"
fi
echo "plan written to $out"
