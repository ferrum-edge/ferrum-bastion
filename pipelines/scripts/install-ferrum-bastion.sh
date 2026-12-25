#!/usr/bin/env bash
# Install a pinned ferrum-bastion CLI release asset after verifying its sha256. Fails closed.
#
# Required environment (no defaults on purpose; fill them from your pinned release):
#   BASTION_VERSION   release tag, for example v1.4.0
#   BASTION_ASSET     asset file name for this runner (raw executable, or .tar.gz containing ferrum-bastion)
#   BASTION_SHA256    expected sha256 of that asset (64 lowercase hex characters)
# Optional:
#   BASTION_LOCAL_ASSET  path to an already-mirrored copy of the asset (air-gapped runners); still verified
#   BASTION_BIN_DIR      install directory (default: $HOME/.local/bin)
#
# Runs with Bash 3.2 or later. Download URL:
#   https://github.com/ferrum-edge/ferrum-bastion/releases/download/<BASTION_VERSION>/<BASTION_ASSET>
set -euo pipefail

die() { echo "install-ferrum-bastion: $*" >&2; exit 1; }

version="${BASTION_VERSION:-}"
asset="${BASTION_ASSET:-}"
expected="${BASTION_SHA256:-}"
[[ -n "$version" && -n "$asset" && -n "$expected" ]] ||
  die "BASTION_VERSION, BASTION_ASSET and BASTION_SHA256 must all be set (pin an exact release; nothing is assumed)"
[[ "$version" =~ ^v?[0-9]+\.[0-9]+\.[0-9]+([.+-][0-9A-Za-z.+-]+)?$ ]] || die "BASTION_VERSION is not a release tag"
[[ "$asset" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || die "BASTION_ASSET must be a plain file name"
[[ "$expected" =~ ^[0-9a-f]{64}$ ]] || die "BASTION_SHA256 must be 64 lowercase hex characters"

bin_dir="${BASTION_BIN_DIR:-$HOME/.local/bin}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

if [[ -n "${BASTION_LOCAL_ASSET:-}" ]]; then
  [[ -f "$BASTION_LOCAL_ASSET" ]] || die "BASTION_LOCAL_ASSET does not exist"
  cp "$BASTION_LOCAL_ASSET" "$work/$asset"
else
  url="https://github.com/ferrum-edge/ferrum-bastion/releases/download/${version}/${asset}"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    --retry 3 --max-time 300 --output "$work/$asset" "$url"
fi

if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$work/$asset" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "$work/$asset" | cut -d' ' -f1)"
fi
[[ "$actual" == "$expected" ]] || die "sha256 mismatch for $asset (expected $expected, got $actual)"

case "$asset" in
  *.tar.gz|*.tgz)
    mkdir "$work/x"
    tar -xzf "$work/$asset" -C "$work/x"
    found=() # filled by a loop: mapfile needs Bash 4, and macOS ships 3.2
    while IFS= read -r file; do found+=("$file"); done < <(find "$work/x" -type f -name ferrum-bastion)
    [[ "${#found[@]}" -eq 1 ]] || die "expected exactly one ferrum-bastion executable in $asset, found ${#found[@]}"
    src="${found[0]}"
    ;;
  *) src="$work/$asset" ;;
esac

mkdir -p "$bin_dir"
install -m 0755 "$src" "$bin_dir/ferrum-bastion"
if [[ -n "${GITHUB_PATH:-}" ]]; then echo "$bin_dir" >> "$GITHUB_PATH"; fi
"$bin_dir/ferrum-bastion" --version
echo "installed ferrum-bastion $version to $bin_dir (sha256 verified)"
