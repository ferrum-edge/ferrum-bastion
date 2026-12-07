#!/usr/bin/env bash
# Static checks for the Azure Terraform modules and blueprints.
#
#   tofu init -backend=false + tofu validate   every terraform/modules/azure/* and blueprints/azure-*
#   tofu test                                  tests/terraform/azure (mock_provider "azurerm")
#   cloud-native/<provider>/render.sh          renders the example inputs (plus a deploy.sh dry run)
#   checkov, trivy config                      if installed (CHECKOV / TRIVY override the binaries)
#
# No cloud access and no credentials: providers are mocked, nothing is planned against a real
# API and nothing is applied. Work happens in a temporary copy so the repository gets no
# .terraform directories or lock files. Set SKIP_SCANNERS=1 to run only the OpenTofu steps.
set -euo pipefail

provider=azure
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "${here}/../../.." && pwd)

tofu_bin=${TOFU:-tofu}
command -v "${tofu_bin}" >/dev/null 2>&1 || { echo "error: ${tofu_bin} not found (OpenTofu >= 1.11 required)" >&2; exit 2; }

work=$(mktemp -d "${TMPDIR:-/tmp}/ferrum-tf-${provider}.XXXXXX")
trap 'rm -rf "${work}"' EXIT
mkdir -p "${work}/tests/terraform"
cp -R "${repo}/terraform" "${work}/terraform"
cp -R "${here}" "${work}/tests/terraform/${provider}"
rm -rf "${work}/tests/terraform/${provider}/.terraform" "${work}/tests/terraform/${provider}/.terraform.lock.hcl"

failures=0
step() { printf '\n==> %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; failures=$((failures + 1)); }

roots=()
for dir in "${work}/terraform/modules/${provider}"/*/ "${work}/terraform/blueprints/${provider}"-*/; do
  [ -d "${dir}" ] && roots+=("${dir%/}")
done

step "tofu fmt -check"
for target in "${roots[@]}" "${work}/tests/terraform/${provider}"; do
  "${tofu_bin}" fmt -check -recursive "${target}" || fail "tofu fmt ${target#"${work}/"}"
done

for root in "${roots[@]}"; do
  rel=${root#"${work}/"}
  step "tofu validate ${rel}"
  if (cd "${root}" && "${tofu_bin}" init -backend=false -input=false -no-color >/dev/null && "${tofu_bin}" validate -no-color); then
    :
  else
    fail "validate ${rel}"
  fi
done

step "tofu test tests/terraform/${provider}"
if (cd "${work}/tests/terraform/${provider}" && "${tofu_bin}" init -backend=false -input=false -no-color >/dev/null && "${tofu_bin}" test -no-color); then
  :
else
  fail "tofu test"
fi

# cloud-native/<provider>: render the example inputs with the shared modules (no cloud calls).
native="${repo}/cloud-native/${provider}"
if [ -x "${native}/render.sh" ]; then
  step "cloud-native/${provider}: render.sh with edge.tfvars.example"
  if TMPDIR="${work}" "${native}/render.sh" "${native}/edge.tfvars.example" "${work}/native-render.out"; then
    if [ -x "${native}/deploy.sh" ]; then
      step "cloud-native/${provider}: deploy.sh dry run"
      TMPDIR="${work}" "${native}/deploy.sh" --project demo-dev --zone europe-west1-b --name demo-dev \
        --network shop --subnet edge --proxy-cidr 10.0.0.0/8 --user-data "${work}/native-render.out" \
        >/dev/null || fail "cloud-native deploy.sh dry run"
    fi
  else
    fail "cloud-native render.sh"
  fi
  if command -v shellcheck >/dev/null 2>&1; then
    step "shellcheck cloud-native/${provider}"
    shellcheck "${native}"/*.sh || fail "shellcheck cloud-native/${provider}"
  fi
fi

if [ "${SKIP_SCANNERS:-0}" != "1" ]; then
  checkov_bin=${CHECKOV:-checkov}
  if command -v "${checkov_bin}" >/dev/null 2>&1; then
    for root in "${roots[@]}"; do
      rel=${root#"${work}/"}
      step "checkov ${rel}"
      # .terraform holds the copied common module; scan only this provider's code.
      "${checkov_bin}" --quiet --compact --framework terraform --skip-download -d "${root}" \
        --skip-path '\.terraform' || fail "checkov ${rel}"
    done
  else
    step "checkov not installed: skipped (pip install checkov, or set CHECKOV)"
  fi

  trivy_bin=${TRIVY:-trivy}
  if command -v "${trivy_bin}" >/dev/null 2>&1; then
    for root in "${roots[@]}"; do
      rel=${root#"${work}/"}
      step "trivy config ${rel}"
      "${trivy_bin}" config --quiet --exit-code 1 --severity MEDIUM,HIGH,CRITICAL \
        --skip-dirs '**/.terraform' "${root}" || fail "trivy ${rel}"
    done
  else
    step "trivy not installed: skipped (set TRIVY to override the binary)"
  fi
fi

if [ "${failures}" -ne 0 ]; then
  printf '\n%d step(s) failed\n' "${failures}" >&2
  exit 1
fi
printf '\nAll %s Terraform checks passed\n' "${provider}"
