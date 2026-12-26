#!/usr/bin/env bash
# Regenerate resources.snippet.yaml and gitforgeops/resources/ from ../reference-service/ferrum-service.toml
# with the Ferrum Alloy CLI of the current suite. The output is generated: never edit it by hand.
#   integrations/alloy/edge/regenerate.sh          # rewrite both
#   integrations/alloy/edge/regenerate.sh --check  # exit 1 when the committed files differ
# ALLOY_CLI_PATH names the CLI (default: ferrum-alloy on PATH). Any other version is refused (exit 2).
# tests/unit/test_alloy_edge_export.py checks, without the CLI, that both are of the suite's version.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
manifest="$here/../reference-service/ferrum-service.toml"
snippet="$here/resources.snippet.yaml"
tree="$here/gitforgeops/resources"

die() { printf 'regenerate: %s\n' "$*" >&2; exit 2; }
case "${1:-}" in "" | --check) ;; *) die "usage: regenerate.sh [--check]" ;; esac

# shellcheck source=tests/lib/suite-pins.sh
. "$root/tests/lib/suite-pins.sh"
version="$(suite_version "$root" alloy)"
commit="$(suite_commit "$root" alloy)"
cli="${ALLOY_CLI_PATH:-ferrum-alloy}"
command -v "$cli" >/dev/null 2>&1 || die "no $cli: cargo install --locked ferrum-alloy-cli --version =$version, or set ALLOY_CLI_PATH"
have="$("$cli" version | sed -n '1s/^ferrum-alloy //p')"
[ "$have" = "$version" ] || die "$cli is version ${have:-unknown}, the current suite pins $version"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
{
  "$cli" edge export --manifest "$manifest" --output "$work/edge.yaml" &&
    "$cli" edge export --manifest "$manifest" --format gitforgeops --output "$work/gitforgeops"
} >"$work/export.log" 2>&1 || { cat "$work/export.log" >&2; die "ferrum-alloy edge export failed"; }

# The snippet is this repository's header, up to the marker line, and the export.
marker="$(grep -nE '^# -{40,}$' "$snippet" | head -n 1 | cut -d: -f1)"
[ -n "$marker" ] || die "$snippet has no marker line"
head -n "$marker" "$snippet" |
  sed -E "s/^(# with ferrum-alloy-cli )v[^ ]+ \([0-9a-f]{40}\)/\1v$version ($commit)/" >"$work/snippet.yaml"
grep -qF "# with ferrum-alloy-cli v$version ($commit)" "$work/snippet.yaml" || die "$snippet has no '# with ferrum-alloy-cli v<version> (<commit>)' line"
cat "$work/edge.yaml" >>"$work/snippet.yaml"

if [ "${1:-}" = "--check" ]; then
  rc=0
  diff -u "$snippet" "$work/snippet.yaml" || rc=1
  diff -ru "$tree" "$work/gitforgeops/resources" || rc=1
  [ "$rc" = 0 ] || { echo "regenerate: the committed export is not that of ferrum-alloy $version; run integrations/alloy/edge/regenerate.sh" >&2; exit 1; }
  echo "regenerate: the committed export is that of ferrum-alloy $version"
else
  cp "$work/snippet.yaml" "$snippet"
  rm -rf "$tree"
  cp -R "$work/gitforgeops/resources" "$tree"
  grep '^seed ' "$work/export.log" || true
  echo "regenerate: wrote $snippet and $tree; run tests/integration/alloy/run.sh to validate them"
fi
