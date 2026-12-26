# shellcheck shell=bash
# What a suite release pins, for the e2e and integration scripts (sourced, no dependencies but awk).
#
# catalog/products/*.yaml list every version, newest first, and a candidate suite adds versions no
# current suite uses. So a script must never take "the first digest" of a product file: it resolves
# the product's version from a suite file, then reads that version's entry.
#
#   suite_current ROOT                         id of the current suite (newest stable, supported)
#   suite_version ROOT PRODUCT [SUITE]         version the suite pins
#   suite_commit ROOT PRODUCT [SUITE]          commit of that version
#   suite_image_digest ROOT PRODUCT [SUITE]    digest of its `default` image
#   suite_binary_sha256 ROOT PRODUCT ASSET [SUITE]
#                                              sha256 of a release binary of that version
#   suite_third_party_image ROOT ID [SUITE]    pinned reference of a third-party image (postgres, ...)
#   nexus_image_is_commit IMAGE COMMIT         the local image was built from COMMIT (revision label)
#
# SUITE defaults to the current suite. Each prints one value, or fails with a message on stderr.

_suite_fail() { printf 'suite-pins: %s\n' "$*" >&2; return 1; }

suite_current() {
  local id
  id="$(for f in "$1"/catalog/releases/*.yaml; do
    awk '
      $1 == "id:" && !id { id = $2 } $1 == "channel:" { channel = $2 } $1 == "supportStatus:" { status = $2 }
      END { q = "[\"\047]"; gsub(q, "", id); gsub(q, "", channel); gsub(q, "", status); if (channel == "stable" && status == "supported") print id }' "$f"
  done | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)"
  [ -n "$id" ] || { _suite_fail "no stable, supported suite in $1/catalog/releases"; return 1; }
  printf '%s\n' "$id"
}

suite_version() {
  local suite="${3:-}" version
  [ -n "$suite" ] || suite="$(suite_current "$1")" || return 1
  [ -f "$1/catalog/releases/$suite.yaml" ] || { _suite_fail "no suite $suite in the catalog"; return 1; }
  version="$(awk -v key="$2:" '
    /^  [a-z]/ { inside = ($1 == "products:") }
    inside && /^    [a-z]/ && $1 == key { gsub(/["\047]/, "", $2); print $2; exit }' "$1/catalog/releases/$suite.yaml")"
  [ -n "$version" ] || { _suite_fail "suite $suite pins no $2"; return 1; }
  printf '%s\n' "$version"
}

# The catalog lines of one product version (from its `- version:` line to the next one).
_suite_entry() {
  local version
  version="$(suite_version "$1" "$2" "${3:-}")" || return 1
  awk -v want="$version" '
    /^  [a-z]/ { inside = 0 }
    /^    - version:/ { v = $3; gsub(/["\047]/, "", v); inside = (v == want) }
    inside' "$1/catalog/products/$2.yaml"
}

suite_commit() {
  local commit
  commit="$(_suite_entry "$1" "$2" "${3:-}" | awk '$1 == "commit:" { gsub(/["\047]/, "", $2); print $2; exit }')"
  [[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { _suite_fail "no commit for $2 of the suite"; return 1; }
  printf '%s\n' "$commit"
}

suite_image_digest() {
  local digest
  digest="$(_suite_entry "$1" "$2" "${3:-}" | awk '/- variant:/ { f = ($3 == "default") } f && $1 == "digest:" { print $2; exit }')"
  [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || { _suite_fail "no default image digest for $2 of the suite"; return 1; }
  printf '%s\n' "$digest"
}

suite_binary_sha256() {
  local sum
  sum="$(_suite_entry "$1" "$2" "${4:-}" | awk -v a="$3" '$1 == "asset:" { f = ($2 == a) } f && $1 == "sha256:" { gsub(/["\047]/, "", $2); print $2; exit }')"
  [[ "$sum" =~ ^[0-9a-f]{64}$ ]] || { _suite_fail "no sha256 for $2 $3 of the suite"; return 1; }
  printf '%s\n' "$sum"
}

# A suite lists its third-party images itself; the first two use catalog/dependencies.yaml (ADR-0012).
suite_third_party_image() {
  local suite="${3:-}" file reference
  [ -n "$suite" ] || suite="$(suite_current "$1")" || return 1
  file="$1/catalog/releases/$suite.yaml"
  [ -f "$file" ] || { _suite_fail "no suite $suite in the catalog"; return 1; }
  case "$suite" in 2026.12.0 | 2026.12.1) file="$1/catalog/dependencies.yaml" ;; esac
  reference="$(awk -v id="$2" '
    { gsub(/["\047]/, "") }
    $1 == "-" && $2 == "id:" { f = ($3 == id) }
    f && $1 == "reference:" { print $2; exit }' "$file")"
  [[ "$reference" =~ @sha256:[0-9a-f]{64}$ ]] || { _suite_fail "suite $suite pins no image $2"; return 1; }
  printf '%s\n' "$reference"
}

# scripts/build-nexus-image.sh labels each image with the commit it was built from. A cached image
# keeps its tag when the pinned commit moves, so the tag alone proves nothing.
nexus_image_is_commit() {
  local revision
  revision="$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$1" 2>/dev/null)" \
    || { _suite_fail "no local image $1"; return 1; }
  [ "$revision" = "$2" ] \
    || { _suite_fail "Nexus image $1 was built from commit '${revision:-unknown}', the suite pins $2: remove it (docker image rm $1) and run again"; return 1; }
}
