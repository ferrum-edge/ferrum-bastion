#!/usr/bin/env bash
# Uninstalls the Helm releases of this directory WITHOUT Bastion (PersistentVolumeClaims are kept).
set -euo pipefail
cd "$(dirname "$0")"

CONTEXT="${KUBE_CONTEXT:-staging-eu-west}"
NAMESPACE=ferrum
HELM_TIMEOUT="${HELM_TIMEOUT:-10m}"

# Match deploy.sh and the CLI runner: drop Helm cluster, namespace and driver overrides so
# helm targets the exact context and kubeconfig selected here.
unset HELM_NAMESPACE HELM_DRIVER HELM_DRIVER_SQL_CONNECTION_STRING
for _v in "${!HELM_KUBE@}"; do
  unset "$_v"
done
unset _v
helm() { command helm --kube-context "$CONTEXT" "$@"; }

RELEASE_LABELS=bastion.ferrumedge.com/environment=staging,bastion.ferrumedge.com/ownership=managed,bastion.ferrumedge.com/stack=shop
refuse() { echo "error: $*" >&2; exit 1; }
# check_release NAME FILTER: refuse to uninstall any release lacking this stack environment's
# ownership labels (BST-5302). A listing failure stops before anything is removed.
check_release() {
  local name=$1 filter=$2 all owned
  all=$(helm list --namespace "$NAMESPACE" --deployed --failed --pending --uninstalling --uninstalled --filter "$filter" -q)
  if ! grep -qxF -- "$name" <<<"$all"; then
    return 0
  fi
  owned=$(helm list --namespace "$NAMESPACE" --deployed --failed --pending --uninstalling --uninstalled --filter "$filter" --selector "$RELEASE_LABELS" -q)
  if grep -qxF -- "$name" <<<"$owned"; then
    return 0
  fi
  refuse "Helm release $NAMESPACE/$name exists and was not created by Bastion for shop/staging (it lacks the release labels $RELEASE_LABELS; BST-5302): nothing was removed"
}

# Before anything is removed.
check_release ferrum-nexus '^(ferrum-nexus)$'
check_release ferrum-foundry '^(ferrum-foundry)$'
check_release ferrum-edge '^(ferrum-edge)$'
check_release ferrum-postgres '^(ferrum-postgres)$'

helm uninstall ferrum-nexus --namespace "$NAMESPACE" --ignore-not-found --wait --timeout "$HELM_TIMEOUT"
helm uninstall ferrum-foundry --namespace "$NAMESPACE" --ignore-not-found --wait --timeout "$HELM_TIMEOUT"
helm uninstall ferrum-edge --namespace "$NAMESPACE" --ignore-not-found --wait --timeout "$HELM_TIMEOUT"
helm uninstall ferrum-postgres --namespace "$NAMESPACE" --ignore-not-found --wait --timeout "$HELM_TIMEOUT"
