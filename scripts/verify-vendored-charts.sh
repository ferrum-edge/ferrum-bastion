#!/usr/bin/env bash
# Verify that every vendored upstream chart under kubernetes/helm/vendor/ is unmodified
# (ADR-0007). Re-hashes each file and compares it with the sha256 list recorded in the
# chart's UPSTREAM.md. Fails on any changed, missing or extra file.
#
# Optionally, --source <ferrum-edge checkout> also re-checks the recorded commit against
# the checkout (blob-by-blob), proving the vendored tree still equals upstream.
#
# Usage: scripts/verify-vendored-charts.sh [--source <ferrum-edge checkout>]
set -euo pipefail

log() { printf 'verify-vendored-charts: %s\n' "$*" >&2; }
die() { log "error: $*"; exit 1; }

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
vendor_root="$repo_root/kubernetes/helm/vendor"
source_dir=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --source) [ "$#" -ge 2 ] || die "--source needs a value"; source_dir="$2"; shift 2 ;;
    -h|--help) sed -n '2,10p' "$0" >&2; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

[ -d "$vendor_root" ] || die "no vendored charts at ${vendor_root#"$repo_root/"}"

failures=0
charts=0
for dir in "$vendor_root"/*/; do
  dir="${dir%/}"
  chart="$(basename "$dir")"
  manifest="$dir/UPSTREAM.md"
  charts=$((charts + 1))
  if [ ! -f "$manifest" ]; then
    log "$chart: UPSTREAM.md missing"
    failures=$((failures + 1))
    continue
  fi

  expected="$(mktemp "${TMPDIR:-/tmp}/bastion-verify.XXXXXX")"
  actual="$(mktemp "${TMPDIR:-/tmp}/bastion-verify.XXXXXX")"
  # Lines inside the ```text block: "<64 hex>  <path>".
  awk '/^```text$/ {inblock=1; next} /^```$/ {inblock=0} inblock && /^[0-9a-f]{64}  / {print}' \
    "$manifest" | LC_ALL=C sort -k2 > "$expected"
  if [ ! -s "$expected" ]; then
    log "$chart: UPSTREAM.md has no checksum list"
    failures=$((failures + 1))
    rm -f "$expected" "$actual"
    continue
  fi
  (cd "$dir" && find . -type f ! -path ./UPSTREAM.md | sed 's|^\./||' | LC_ALL=C sort) \
    | while IFS= read -r f; do printf '%s  %s\n' "$(sha256_of "$dir/$f")" "$f"; done \
    | LC_ALL=C sort -k2 > "$actual"

  if ! diff -u "$expected" "$actual" > /dev/null; then
    log "$chart: vendored files differ from UPSTREAM.md (- recorded, + on disk):"
    diff -u "$expected" "$actual" | sed -n '3,$p' | grep -E '^[-+]' >&2 || true
    failures=$((failures + 1))
  else
    log "$chart: $(wc -l < "$expected" | tr -d ' ') files match UPSTREAM.md"
  fi
  rm -f "$expected" "$actual"

  if [ -n "$source_dir" ]; then
    commit="$(awk -F'`' '/^\| Commit \|/ {print $2; exit}' "$manifest")"
    path="$(awk -F'`' '/^\| Path \|/ {print $2; exit}' "$manifest")"
    [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || die "$chart: no commit recorded in UPSTREAM.md"
    mismatch=0
    count=0
    while IFS= read -r line; do
      blob="$(awk '{print $3}' <<<"${line%%$'\t'*}")"
      p="${line#*$'\t'}"
      sub="${p#"$path/"}"
      if [ ! -f "$dir/$sub" ] || [ "$(git hash-object --no-filters "$dir/$sub")" != "$blob" ]; then
        log "$chart: $sub does not match $p at $commit"
        mismatch=1
      fi
      count=$((count + 1))
    done < <(git -C "$source_dir" ls-tree -r "$commit" -- "$path")
    [ "$count" -gt 0 ] || { log "$chart: $path not found at $commit in $source_dir"; mismatch=1; }
    if [ "$mismatch" -eq 0 ]; then
      log "$chart: $count files equal $path at $commit"
    else
      failures=$((failures + 1))
    fi
  fi
done

[ "$charts" -gt 0 ] || die "no vendored charts found"
if [ "$failures" -ne 0 ]; then
  die "$failures vendored chart(s) failed verification; never edit kubernetes/helm/vendor/ by hand"
fi
log "all $charts vendored chart(s) verified"
