#!/usr/bin/env bash
# Archive a built CLI with its licenses, README and changelog.
#
# usage: scripts/release/package-cli.sh <binary> <platform> <version> <output directory>
#   <platform>  the asset name's platform, for example linux-x86_64
set -euo pipefail

[ "$#" -eq 4 ] || { echo "usage: $0 <binary> <platform> <version> <output directory>" >&2; exit 2; }
binary="$1"
name="ferrum-bastion-$2-$3"
mkdir -p "$4"
out="$(cd "$4" && pwd)"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
install -m 0755 "$binary" "$stage/$name/ferrum-bastion"
cp "$root/LICENSE" "$root/LICENSE-COMMERCIAL.md" "$root/README.md" "$root/CHANGELOG.md" "$stage/$name/"
tar -C "$stage" -czf "$out/$name.tar.gz" "$name"
