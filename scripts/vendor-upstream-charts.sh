#!/usr/bin/env bash
# Vendor the upstream Ferrum Edge Helm charts byte-for-byte (ADR-0007).
#
# The upstream charts/ferrum-gateway and charts/ferrum-mesh are not published to any
# Helm/OCI repository (ferrum-edge docs/support_policy.md:106-108), so Bastion copies
# them from a local checkout of https://github.com/ferrum-edge/ferrum-edge at a
# release tag into kubernetes/helm/vendor/<chart>/ and records provenance in
# kubernetes/helm/vendor/<chart>/UPSTREAM.md.
#
# Safety checks (fail closed):
#   * the checkout HEAD equals the commit recorded for the tag in
#     catalog/products/edge.yaml (or, for a release not in the catalog yet, the --commit that
#     scripts/suite-release.py resolved from GitHub), and the tag resolves to that same commit;
#   * the chart directories have no uncommitted changes or untracked files;
#   * every copied file's git blob hash equals the blob recorded in the commit
#     tree, and the file set equals the tree's file set (byte-for-byte proof).
#
# Usage:
#   scripts/vendor-upstream-charts.sh --source <ferrum-edge checkout> [--tag v1.0.1]
#       [--chart <name>]... [--dest kubernetes/helm/vendor/<dir>] [--commit <sha>]
#
# A chart that changed in a new Edge release is vendored beside the old one, which the older
# suite still uses: scripts/suite-release.py prints the --chart/--dest to use (ADR-0012).
#
# Verify later (CI) with scripts/verify-vendored-charts.sh.
# Markdown backticks in printf format strings are intentional.
# shellcheck disable=SC2016
set -euo pipefail

readonly UPSTREAM_REPO="https://github.com/ferrum-edge/ferrum-edge"
readonly CHARTS=(ferrum-gateway ferrum-mesh)

log() { printf 'vendor-upstream-charts: %s\n' "$*" >&2; }
die() { log "error: $*"; exit 1; }

usage() {
  cat >&2 <<'USAGE'
usage: scripts/vendor-upstream-charts.sh --source <path to ferrum-edge checkout> [--tag <tag>]
         [--chart <name>]... [--dest kubernetes/helm/vendor/<dir>] [--commit <sha>]

  --source <dir>   local git checkout of https://github.com/ferrum-edge/ferrum-edge
  --tag <tag>      release tag to vendor (default: the newest version in catalog/products/edge.yaml)
  --chart <name>   vendor only this chart (repeatable; default: ferrum-gateway and ferrum-mesh)
  --dest <dir>     directory for the chart, relative to the repository root and under
                   kubernetes/helm/vendor/ (needs exactly one --chart; default:
                   kubernetes/helm/vendor/<chart>)
  --commit <sha>   the tag's commit, for a release not in catalog/products/edge.yaml yet; must
                   equal the catalog's commit when the catalog has the tag
USAGE
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
catalog="$repo_root/catalog/products/edge.yaml"
vendor_root="$repo_root/kubernetes/helm/vendor"

source_dir=""
tag=""
selected=()
dest_override=""
commit_override=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --source) [ "$#" -ge 2 ] || die "--source needs a value"; source_dir="$2"; shift 2 ;;
    --tag) [ "$#" -ge 2 ] || die "--tag needs a value"; tag="$2"; shift 2 ;;
    --chart) [ "$#" -ge 2 ] || die "--chart needs a value"; selected+=("$2"); shift 2 ;;
    --dest) [ "$#" -ge 2 ] || die "--dest needs a value"; dest_override="$2"; shift 2 ;;
    --commit) [ "$#" -ge 2 ] || die "--commit needs a value"; commit_override="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage; die "unknown argument: $1" ;;
  esac
done

[ -n "$source_dir" ] || { usage; die "--source is required"; }
[ -d "$source_dir/.git" ] || [ -f "$source_dir/.git" ] || die "$source_dir is not a git checkout"
[ -f "$catalog" ] || die "catalog not found: $catalog"
command -v git >/dev/null 2>&1 || die "git is required"

if [ "${#selected[@]}" -eq 0 ]; then
  selected=("${CHARTS[@]}")
fi
for chart in "${selected[@]}"; do
  case " ${CHARTS[*]} " in
    *" $chart "*) ;;
    *) die "unknown chart $chart (known: ${CHARTS[*]})" ;;
  esac
done
if [ -n "$dest_override" ]; then
  [ "${#selected[@]}" -eq 1 ] || die "--dest needs exactly one --chart"
  [[ "$dest_override" =~ ^kubernetes/helm/vendor/[a-z0-9][a-z0-9.-]*$ ]] \
    || die "--dest must be kubernetes/helm/vendor/<dir> (got $dest_override)"
fi

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

# Read "tag:" / "commit:" pairs from the catalog's versions list (plain YAML, no yq needed).
catalog_commit_for_tag() {
  awk -v want="$1" '
    /^[[:space:]]+tag:[[:space:]]/ { t=$2; gsub(/"/, "", t); next }
    /^[[:space:]]+commit:[[:space:]]/ { c=$2; gsub(/"/, "", c); if (t == want) { print c; exit } }
  ' "$catalog"
}

if [ -z "$tag" ]; then
  tag="$(awk '/^[[:space:]]+tag:[[:space:]]v/ { t=$2; gsub(/"/, "", t); print t; exit }' "$catalog")"
  [ -n "$tag" ] || die "could not read a tag from $catalog"
fi
[[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "tag must look like vX.Y.Z (got $tag)"

expected_commit="$(catalog_commit_for_tag "$tag")"
if [ -n "$commit_override" ]; then
  [[ "$commit_override" =~ ^[0-9a-f]{40}$ ]] || die "--commit must be a full 40-hex commit"
  if [ -n "$expected_commit" ] && [ "$expected_commit" != "$commit_override" ]; then
    die "--commit $commit_override differs from the commit $expected_commit the catalog records for $tag"
  fi
  expected_commit="$commit_override"
fi
[[ "$expected_commit" =~ ^[0-9a-f]{40}$ ]] \
  || die "no commit recorded for $tag in $catalog; pass the commit scripts/suite-release.py printed with --commit"

head_commit="$(git -C "$source_dir" rev-parse HEAD)"
[ "$head_commit" = "$expected_commit" ] \
  || die "checkout HEAD is $head_commit, catalog records $expected_commit for $tag"
tag_commit="$(git -C "$source_dir" rev-parse --verify --quiet "refs/tags/$tag^{commit}" || true)"
[ "$tag_commit" = "$expected_commit" ] \
  || die "tag $tag resolves to '${tag_commit:-<missing>}' in the checkout, expected $expected_commit"

commit_date="$(git -C "$source_dir" show -s --format=%cI "$expected_commit")"
vendored_on="$(date -u +%Y-%m-%d)"

for chart in "${selected[@]}"; do
  rel="charts/$chart"
  [ -d "$source_dir/$rel" ] || die "$rel not found in checkout"
  dirty="$(git -C "$source_dir" status --porcelain --untracked-files=all -- "$rel")"
  [ -z "$dirty" ] || die "$rel has local modifications or untracked files in the checkout"
  # Ignored files would be copied by cp but are not part of the commit.
  ignored="$(git -C "$source_dir" ls-files --others --ignored --exclude-standard -- "$rel")"
  [ -z "$ignored" ] || die "$rel contains git-ignored files; use a clean checkout"

  dest="$vendor_root/$chart"
  if [ -n "$dest_override" ]; then
    dest="$repo_root/$dest_override"
  fi
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/bastion-vendor.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT

  # Copy every committed file (git ls-files keeps the set equal to the commit tree).
  while IFS= read -r -d '' path; do
    sub="${path#"$rel/"}"
    mkdir -p "$tmp/$(dirname "$sub")"
    cp -p "$source_dir/$path" "$tmp/$sub"
  done < <(git -C "$source_dir" ls-files -z -- "$rel")

  # Byte-for-byte proof: blob hash of each copied file == blob in the commit tree.
  tree_count=0
  while IFS= read -r line; do
    mode_type_blob="${line%%$'\t'*}"
    path="${line#*$'\t'}"
    blob="$(awk '{print $3}' <<<"$mode_type_blob")"
    sub="${path#"$rel/"}"
    [ -f "$tmp/$sub" ] || die "$path is in the commit tree but was not copied"
    actual="$(git hash-object --no-filters "$tmp/$sub")"
    [ "$actual" = "$blob" ] || die "$path differs from the committed blob ($actual != $blob)"
    tree_count=$((tree_count + 1))
  done < <(git -C "$source_dir" ls-tree -r "$expected_commit" -- "$rel")
  copied_count="$(find "$tmp" -type f | wc -l | tr -d ' ')"
  [ "$copied_count" -eq "$tree_count" ] \
    || die "$chart: copied $copied_count files but the commit tree has $tree_count"

  [ ! -e "$tmp/UPSTREAM.md" ] || die "$rel contains an UPSTREAM.md file; refusing to overwrite it"
  chart_version="$(awk '/^version:/ {print $2; exit}' "$tmp/Chart.yaml" | tr -d '"')"
  app_version="$(awk '/^appVersion:/ {print $2; exit}' "$tmp/Chart.yaml" | tr -d '"')"

  {
    printf '# %s (vendored upstream chart, DO NOT EDIT)\n\n' "$chart"
    printf 'This directory is a byte-for-byte copy of `%s` from the Ferrum Edge repository.\n' "$rel"
    printf 'Local edits are forbidden (ADR-0007). Re-vendor with `scripts/vendor-upstream-charts.sh`\n'
    printf 'and verify with `scripts/verify-vendored-charts.sh`. Customize through values files only.\n\n'
    printf '| Field | Value |\n|---|---|\n'
    printf '| Repository | %s |\n' "$UPSTREAM_REPO"
    printf '| Path | `%s` |\n' "$rel"
    printf '| Tag | `%s` |\n' "$tag"
    printf '| Commit | `%s` |\n' "$expected_commit"
    printf '| Commit date | %s |\n' "$commit_date"
    printf '| Chart version / appVersion | `%s` / `%s` |\n' "$chart_version" "$app_version"
    printf '| Vendored on | %s |\n' "$vendored_on"
    printf '| Files | %s |\n\n' "$tree_count"
    printf '## File checksums (sha256)\n\n'
    printf 'Paths are relative to this directory. `UPSTREAM.md` itself is not listed.\n\n'
    printf '```text\n'
    (cd "$tmp" && find . -type f ! -path ./UPSTREAM.md.tmp | sed 's|^\./||' | LC_ALL=C sort) | while IFS= read -r f; do
      printf '%s  %s\n' "$(sha256_of "$tmp/$f")" "$f"
    done
    printf '```\n'
  } > "$tmp/UPSTREAM.md.tmp"
  mv "$tmp/UPSTREAM.md.tmp" "$tmp/UPSTREAM.md"

  rm -rf "$dest"
  mkdir -p "$vendor_root"
  mv "$tmp" "$dest"
  chmod 0755 "$dest"
  trap - EXIT
  log "vendored $rel @ $tag ($expected_commit): $tree_count files -> ${dest#"$repo_root/"}"
done

"$repo_root/scripts/verify-vendored-charts.sh"
