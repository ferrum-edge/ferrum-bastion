#!/usr/bin/env bash
# Create a kubeconfig context for a managed Kubernetes cluster after an OIDC cloud login.
# The context name must equal the stack target's `kubernetes.context`: Bastion always uses an
# explicit context and never the current default (stack schema, kubernetesTarget.context).
#
# Environment: CLUSTER_LOGIN (eks | aks), CLUSTER_NAME, CLUSTER_LOCATION (EKS region or AKS
# resource group), KUBE_CONTEXT. Uses the provider CLIs (aws, az, optionally kubelogin) only.
set -euo pipefail

: "${CLUSTER_NAME:?CLUSTER_NAME is required}"
: "${CLUSTER_LOCATION:?CLUSTER_LOCATION is required}"
: "${KUBE_CONTEXT:?KUBE_CONTEXT is required (must equal the stack target kubernetes.context)}"

case "${CLUSTER_LOGIN:-}" in
  eks)
    aws eks update-kubeconfig --name "$CLUSTER_NAME" --region "$CLUSTER_LOCATION" --alias "$KUBE_CONTEXT"
    ;;
  aks)
    az aks get-credentials --resource-group "$CLUSTER_LOCATION" --name "$CLUSTER_NAME" \
      --context "$KUBE_CONTEXT" --overwrite-existing
    # Entra ID-integrated clusters need the exec credential plugin to use the az login session.
    if command -v kubelogin >/dev/null 2>&1; then kubelogin convert-kubeconfig -l azurecli; fi
    ;;
  *)
    echo "CLUSTER_LOGIN must be eks or aks (GKE: use your provider tooling, see pipelines/README.md)" >&2
    exit 1
    ;;
esac
kubectl config get-contexts "$KUBE_CONTEXT" >/dev/null
echo "kubeconfig context $KUBE_CONTEXT ready"
