#!/usr/bin/env bash
# Every copy of the canonical Ferrum Edge unit must be byte-identical to vm/systemd/ferrum-edge.service.
# Copies: ansible/roles/*/files/ferrum-edge.service, terraform/**/ferrum-edge.service and the unit
# embedded in vm/cloud-init/ferrum-edge.yaml (write_files content block). Missing copies are
# skipped (the bundle may not exist yet); a copy that differs fails with a diff.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
canonical="$repo/vm/systemd/ferrum-edge.service"
[[ -f "$canonical" ]] || { echo "FAIL: $canonical is missing" >&2; exit 1; }

copies=()
while IFS= read -r -d '' file; do
  copies+=("$file")
done < <(find "$repo/ansible/roles" "$repo/terraform" -type f -name 'ferrum-edge.service' -print0 2>/dev/null || true)

# The cloud-init copy is a literal block indented by six spaces under its write_files path.
cloud_init="$repo/vm/cloud-init/ferrum-edge.yaml"
tmpdir=$(mktemp -d "${TMPDIR:-/tmp}/bastion-unit-parity.XXXXXX")
trap 'rm -rf -- "$tmpdir"' EXIT
if [[ -f "$cloud_init" ]]; then
  awk '
    /^  - path: \/etc\/systemd\/system\/ferrum-edge\.service$/ { found = 1; next }
    found && /^    content: \|$/ { inblock = 1; next }
    inblock && /^  - path: / { exit }
    inblock { sub(/^      /, ""); print }
  ' "$cloud_init" >"$tmpdir/cloud-init.ferrum-edge.service"
  # Blank lines inside the block carry no indentation; trailing blank lines are not part of the unit.
  python3 -c 'import sys; p = sys.argv[1]; s = open(p).read().rstrip("\n") + "\n"; open(p, "w").write(s)' \
    "$tmpdir/cloud-init.ferrum-edge.service"
  copies+=("$tmpdir/cloud-init.ferrum-edge.service")
fi

if [[ ${#copies[@]} -eq 0 ]]; then
  echo "skip: no copies of ferrum-edge.service under ansible/roles or terraform"
  exit 0
fi

failed=0
for copy in "${copies[@]}"; do
  rel=${copy#"$repo"/}
  [[ "$copy" == "$tmpdir"/* ]] && rel="vm/cloud-init/ferrum-edge.yaml (embedded unit)"
  if cmp -s "$canonical" "$copy"; then
    echo "ok: $rel"
  else
    echo "FAIL: $rel differs from vm/systemd/ferrum-edge.service" >&2
    diff -u "$canonical" "$copy" >&2 || true
    failed=1
  fi
done
exit "$failed"
