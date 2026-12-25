#!/usr/bin/env bash
# Archive the native bundles, examples, catalog and documentation of the checked-out commit.
#
# usage: scripts/release/package-bundles.sh <version> <output directory>
#
# `tests/` ships because the documentation cites its results files and scripts as evidence. The
# CLI's source stays out: tests/release checks that only contributor pages link to it.
set -euo pipefail

[ "$#" -eq 2 ] || { echo "usage: $0 <version> <output directory>" >&2; exit 2; }
version="$1"
mkdir -p "$2"
out="$(cd "$2" && pwd)"
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

git archive --format=tar.gz --prefix="ferrum-bastion-bundles-${version}/" \
  -o "$out/ferrum-bastion-bundles-${version}.tar.gz" HEAD -- \
  LICENSE LICENSE-COMMERCIAL.md README.md CHANGELOG.md SECURITY.md CONTRIBUTING.md CLAUDE.md \
  catalog schemas profiles containers vm ansible kubernetes terraform cloud-native integrations \
  pipelines gitops examples docs cli/README.md scripts tests ':(exclude)tests/unit'
