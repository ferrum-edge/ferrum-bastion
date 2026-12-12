#!/usr/bin/env bash
# Install pinned CI tools for linux/amd64 into $TOOLS_BIN (default: $RUNNER_TEMP/bastion-tools/bin)
# after verifying each download against the sha256 recorded here. Bump a version only together with
# its checksum, taken from the project's own published checksum file.
#
# usage: scripts/ci/install-tools.sh helm tofu kind kubectl kubeconform gitleaks actionlint
set -euo pipefail

TOOLS_BIN="${TOOLS_BIN:-${RUNNER_TEMP:-/tmp}/bastion-tools/bin}"
mkdir -p "$TOOLS_BIN"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

HELM_VERSION=4.2.0
HELM_SHA256=97dbeb971be4ac4b27e3839976d9564c0fb35c6f3b1da89dd1e292d236af4096
TOFU_VERSION=1.13.11
TOFU_SHA256=a1a6709a90d0e83a8ad8108df9a1aeec7e9d33127670e5a4ccbe244125a79e44
KIND_VERSION=0.32.0
KIND_SHA256=50030de23cf40a18505f20426f6a8506bedf13c6e509244bd1fa9463721b0f54
KUBECTL_VERSION=1.37.3
KUBECTL_SHA256=9a1b55af2795b25dd288dbef62387db9b5530087ab918d28c6ad067f2e3cb07c
KUBECONFORM_VERSION=0.8.0
KUBECONFORM_SHA256=9bc2bffbf71f261128533edaf912153948b7ff238f9a531ae6d34466ec287883
GITLEAKS_VERSION=8.30.1
GITLEAKS_SHA256=551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb
ACTIONLINT_VERSION=1.7.12
ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8

fetch() { # url sha256 dest
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$3" "$1"
  echo "$2  $3" | sha256sum -c --quiet -
}

for tool in "$@"; do
  case "$tool" in
    helm)
      fetch "https://get.helm.sh/helm-v${HELM_VERSION}-linux-amd64.tar.gz" "$HELM_SHA256" "$work/helm.tgz"
      tar -xzf "$work/helm.tgz" -C "$work" linux-amd64/helm
      install -m 0755 "$work/linux-amd64/helm" "$TOOLS_BIN/helm" ;;
    tofu)
      fetch "https://github.com/opentofu/opentofu/releases/download/v${TOFU_VERSION}/tofu_${TOFU_VERSION}_linux_amd64.tar.gz" "$TOFU_SHA256" "$work/tofu.tgz"
      tar -xzf "$work/tofu.tgz" -C "$work" tofu
      install -m 0755 "$work/tofu" "$TOOLS_BIN/tofu" ;;
    kind)
      fetch "https://github.com/kubernetes-sigs/kind/releases/download/v${KIND_VERSION}/kind-linux-amd64" "$KIND_SHA256" "$work/kind"
      install -m 0755 "$work/kind" "$TOOLS_BIN/kind" ;;
    kubectl)
      fetch "https://dl.k8s.io/release/v${KUBECTL_VERSION}/bin/linux/amd64/kubectl" "$KUBECTL_SHA256" "$work/kubectl"
      install -m 0755 "$work/kubectl" "$TOOLS_BIN/kubectl" ;;
    kubeconform)
      fetch "https://github.com/yannh/kubeconform/releases/download/v${KUBECONFORM_VERSION}/kubeconform-linux-amd64.tar.gz" "$KUBECONFORM_SHA256" "$work/kubeconform.tgz"
      tar -xzf "$work/kubeconform.tgz" -C "$work" kubeconform
      install -m 0755 "$work/kubeconform" "$TOOLS_BIN/kubeconform" ;;
    gitleaks)
      fetch "https://github.com/gitleaks/gitleaks/releases/download/v${GITLEAKS_VERSION}/gitleaks_${GITLEAKS_VERSION}_linux_x64.tar.gz" "$GITLEAKS_SHA256" "$work/gitleaks.tgz"
      tar -xzf "$work/gitleaks.tgz" -C "$work" gitleaks
      install -m 0755 "$work/gitleaks" "$TOOLS_BIN/gitleaks" ;;
    actionlint)
      fetch "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/actionlint_${ACTIONLINT_VERSION}_linux_amd64.tar.gz" "$ACTIONLINT_SHA256" "$work/actionlint.tgz"
      tar -xzf "$work/actionlint.tgz" -C "$work" actionlint
      install -m 0755 "$work/actionlint" "$TOOLS_BIN/actionlint" ;;
    *) echo "install-tools: unknown tool $tool" >&2; exit 2 ;;
  esac
  echo "installed $tool"
done

if [ -n "${GITHUB_PATH:-}" ]; then echo "$TOOLS_BIN" >> "$GITHUB_PATH"; fi
