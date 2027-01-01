#!/usr/bin/env bash
# Integration test for the Ansible bundle (ansible/): static checks, then a real converge of the
# binary-method Edge role into an Ubuntu 24.04 container that runs systemd as PID 1.
#
#   tests/integration/ansible/run.sh                # static checks + converge
#   tests/integration/ansible/run.sh --static-only  # yamllint, ansible-lint, syntax-check and
#                                                    # the controller-only existing-install and
#                                                    # remove checks
#
# Needs: docker, python3, ansible-core >= 2.17, ansible-lint, yamllint and the community.docker
# collection (docker connection plugin). BASTION_IT_COLLECTIONS_PATH is passed to Ansible as
# ANSIBLE_COLLECTIONS_PATH when set. The converge downloads the Edge release binary from GitHub.
# Scratch output: tests/integration/ansible/.work/ (git-ignored); evidence (redacted logs and
# RESULTS.md): tests/integration/ansible/.work/evidence/. The container and the test image tag
# are removed at the end (BASTION_IT_KEEP_IMAGE=1 keeps the image for faster reruns).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
# shellcheck source=tests/lib/suite-pins.sh
. "$repo/tests/lib/suite-pins.sh"
bundle="$repo/ansible"
image="ferrum-bastion-test/ubuntu2404-systemd:local"
work_parent="${BASTION_IT_TMPDIR:-$here/.work}"
evidence="${BASTION_IT_EVIDENCE_DIR:-$here/.work/evidence}"
keep_image="${BASTION_IT_KEEP_IMAGE:-0}"
static_only=0
if [[ "${1:-}" == "--static-only" ]]; then static_only=1; fi

log() { printf '[ansible-it] %s\n' "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }
now() { python3 -c 'import time; print(f"{time.time():.3f}")'; }
elapsed() { python3 -c "import sys; print(f'{float(sys.argv[2]) - float(sys.argv[1]):.1f}')" "$1" "$2"; }

for tool in docker python3 ansible-playbook ansible-lint yamllint ansible-galaxy; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
if [[ -n "${BASTION_IT_COLLECTIONS_PATH:-}" ]]; then
  export ANSIBLE_COLLECTIONS_PATH="$BASTION_IT_COLLECTIONS_PATH"
fi
export ANSIBLE_NOCOLOR=1 ANSIBLE_FORCE_COLOR=0 ANSIBLE_RETRY_FILES_ENABLED=0
ansible-galaxy collection list community.docker 2>/dev/null | grep -q '^community\.docker ' \
  || die "the community.docker collection is required (ansible-galaxy collection install community.docker)"

mkdir -p "$work_parent" "$evidence"
find "$evidence" -maxdepth 1 -type f \( -name '*.log' -o -name '*.md' \) -exec rm -f {} +
work=$(mktemp -d "$work_parent/bastion-ansible-it.XXXXXX")
container="bastion-ansible-it-$(basename "$work" | tr -cd 'a-zA-Z0-9' | tr '[:upper:]' '[:lower:]')"
foundry_container="$container-foundry"
results=()
status="FAIL"
image_built=0
secret_values=()

record() { results+=("| $1 | $2 | $3 |"); }

# Redacted copy of a log into the evidence directory (every test secret value is replaced).
capture() {
  local src=$1 dest=$2
  python3 -I -c '
import os, sys
data = open(sys.argv[1], encoding="utf-8", errors="replace").read()
for key, value in os.environ.items():
    if key.startswith("BASTION_SECRET_") and value:
        data = data.replace(value, "[REDACTED]")
open(sys.argv[2], "w", encoding="utf-8").write(data)
' "$src" "$dest"
}

write_results() {
  {
    printf '# Ansible integration results\n\n'
    printf 'Overall: **%s** (%s)\n\n' "$status" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf -- '- ansible-core: %s\n' "$(ansible --version 2>/dev/null | head -1)"
    printf -- '- ansible-lint: %s\n' "$(ansible-lint --version 2>/dev/null | head -1)"
    printf -- '- Docker: %s (%s)\n' "$(docker version --format '{{.Server.Version}}' 2>/dev/null || echo n/a)" \
      "$(docker info --format '{{.OSType}}/{{.Architecture}}' 2>/dev/null || echo n/a)"
    printf -- '- Target: %s (systemd PID 1, privileged container)\n\n' "$image"
    printf '| Step | Result | Seconds |\n|---|---|---|\n'
    printf '%s\n' ${results[@]+"${results[@]}"}
  } >"$evidence/RESULTS.md"
}

cleanup() {
  local rc=$?
  set +e
  if [[ $rc -ne 0 ]]; then
    for f in "$work"/*.log; do [[ -f "$f" ]] && capture "$f" "$evidence/$(basename "$f")"; done
    if docker inspect "$container" >/dev/null 2>&1; then
      docker exec "$container" journalctl -u ferrum-edge.service --no-pager -n 200 >"$work/journal.log" 2>&1
      capture "$work/journal.log" "$evidence/journal.log"
    fi
  fi
  if docker inspect "$container" >/dev/null 2>&1; then
    docker rm -f "$container" >/dev/null 2>&1 || log "could not remove container $container"
  fi
  if docker inspect "$foundry_container" >/dev/null 2>&1; then
    docker rm -f "$foundry_container" >/dev/null 2>&1 || log "could not remove container $foundry_container"
  fi
  if [[ $image_built -eq 1 && "$keep_image" != "1" ]]; then
    docker image rm "$image" >/dev/null 2>&1 || log "could not remove image $image"
  fi
  write_results
  case "$work" in
    "$work_parent"/bastion-ansible-it.?*) rm -rf -- "$work" ;;
  esac
  log "results: $evidence/RESULTS.md ($status)"
  exit "$rc"
}
trap cleanup EXIT

# --- static checks --------------------------------------------------------------------------
t0=$(now)
(cd "$repo" && yamllint -s -c .yamllint.yaml ansible tests/integration/ansible vm) >"$work/yamllint.log" 2>&1 \
  || { cat "$work/yamllint.log" >&2; die "yamllint"; }
record "yamllint (ansible/, vm/, tests/integration/ansible/)" pass "$(elapsed "$t0" "$(now)")"

t0=$(now)
(cd "$bundle" && ansible-lint --offline --strict --profile production) >"$work/ansible-lint.log" 2>&1 \
  || { cat "$work/ansible-lint.log" >&2; die "ansible-lint"; }
record "ansible-lint --profile production --strict" pass "$(elapsed "$t0" "$(now)")"

t0=$(now)
pb_count=0
for playbook in "$bundle"/playbooks/*.yml; do
  pb_count=$((pb_count + 1))
  (cd "$bundle" && ansible-playbook --syntax-check -i inventories/examples/static.yml "$playbook") \
    >>"$work/syntax.log" 2>&1 || { cat "$work/syntax.log" >&2; die "syntax-check $(basename "$playbook")"; }
done
record "ansible-playbook --syntax-check (${pb_count} playbooks)" pass "$(elapsed "$t0" "$(now)")"

# ferrum_host's existing-installation check, on the controller against fixture directories and
# fixture unit states (no target, no Docker): a host without an ownership record is refused when it
# already holds Ferrum files or units, unless the data was kept by this stack's own removal or
# bastion_adopt_host is set.
t0=$(now)
fx="$work/existing-install"
existing() { # existing <name> <pass|refuse> [ansible-playbook args...]
  local name=$1 expect=$2 rc=0
  shift 2
  ANSIBLE_ROLES_PATH="$bundle/roles" ansible-playbook -i localhost, "$here/existing-install.yml" \
    -e "fixture_root=$fx" "$@" >"$work/existing-$name.log" 2>&1 || rc=$?
  if [[ "$expect" == pass && $rc -ne 0 ]]; then
    tail -30 "$work/existing-$name.log" >&2
    die "existing-install $name: expected success, got exit $rc"
  fi
  if [[ "$expect" == refuse ]] && { [[ $rc -eq 0 ]] || ! grep -q 'bastion_adopt_host=true' "$work/existing-$name.log"; }; then
    tail -30 "$work/existing-$name.log" >&2
    die "existing-install $name: expected a refusal naming bastion_adopt_host"
  fi
}
reset_fixture() { rm -rf -- "$fx"; mkdir -p "$fx/etc-ferrum" "$fx/var-lib-ferrum"; }
kept_marker() { # kept_marker <stack> <environment> [target]: what ferrum_host's remove.yml writes into kept data
  if [[ -n "${3:-}" ]]; then
    printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "%s", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "%s", "target": "%s"}\n' \
      "$2" "$1" "$3" >"$fx/var-lib-ferrum/.bastion-kept.json"
  else
    printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "%s", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "%s"}\n' \
      "$2" "$1" >"$fx/var-lib-ferrum/.bastion-kept.json"
  fi
}
unit() { # unit <name> <state> <status>: one unit as service_facts reports it under systemd
  printf '{"fixture_services": {"%s": {"name": "%s", "state": "%s", "status": "%s", "source": "systemd"}}}' \
    "$1" "$1" "$2" "$3"
}
reset_fixture
existing empty pass # empty directories, as on a fresh host
touch "$fx/etc-ferrum/ferrum-edge.env"
existing standalone-config refuse
grep -qF "$fx/etc-ferrum/ferrum-edge.env" "$work/existing-standalone-config.log" || die "the refusal does not name the file it found"
existing standalone-config-adopt pass -e bastion_adopt_host=true
reset_fixture
touch "$fx/var-lib-ferrum/ferrum.db"
existing standalone-data refuse
kept_marker it ansible
existing kept-by-this-stack pass
existing kept-legacy-targeted-refuse refuse -e bastion_target=vm-a
existing kept-legacy-targeted-adopt pass -e bastion_target=vm-a -e bastion_adopt_legacy_target=true
existing kept-legacy-host-allowlist-refuse refuse -e bastion_target=vm-a -e '{"bastion_adopt_legacy_target_hosts": ["other-host"]}'
existing kept-legacy-host-allowlist-pass pass -e bastion_target=vm-a -e '{"bastion_adopt_legacy_target_hosts": ["localhost"]}'
kept_marker it ansible vm-a
existing kept-same-target pass -e bastion_target=vm-a
existing kept-other-target refuse -e bastion_target=vm-b
existing kept-targeted-untargeted-refuse refuse
kept_marker other-stack ansible
existing kept-by-other-stack refuse
# The paths the product roles replace or remove: a custom ferrum_edge_config_dir, the binary.
reset_fixture
mkdir -p "$fx/etc-ferrum-edge" && touch "$fx/etc-ferrum-edge/resources.yaml"
existing custom-edge-config refuse
grep -qF "$fx/etc-ferrum-edge/resources.yaml" "$work/existing-custom-edge-config.log" || die "the refusal does not name the custom config file"
reset_fixture
mkdir -p "$fx/usr-local-bin" && touch "$fx/usr-local-bin/ferrum-edge"
existing binary refuse
grep -qF "$fx/usr-local-bin/ferrum-edge" "$work/existing-binary.log" || die "the refusal does not name the binary"
# A unit counts when it runs or is installed in any state (a stopped install, the Packer image's
# enabled unit); a unit systemd reports as not-found does not.
reset_fixture
existing stopped-unit refuse -e "$(unit ferrum-edge.service stopped enabled)"
grep -qF "ferrum-edge.service (stopped, enabled)" "$work/existing-stopped-unit.log" || die "the refusal does not name the unit"
existing disabled-unit refuse -e "$(unit ferrum-nexus.service inactive disabled)"
existing running-unit refuse -e "$(unit ferrum-edge.service running not-found)"
existing absent-unit pass -e "$(unit ferrum-edge.service inactive not-found)"
record "ferrum_host on a host without a record: refuses existing config (also in a custom ferrum_edge_config_dir), data (also another stack's or target's kept data), the binary, and a running or installed unit; takes back its own kept data, adopts with bastion_adopt_host=true (19 scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# ferrum_host's removal check (remove.yml), on the controller against fixtures: a recorded host of
# this stack, or kept data whose every directory carries this stack's marker and nothing else of
# an installation beside it; anything else is refused before any change.
t0=$(now)
remove_check() { # remove_check <name> <refuse-record|refuse|runs|nothing> [ansible-playbook args...]
  local name=$1 expect=$2 rc=0 log
  shift 2
  log="$work/remove-check-$name.log"
  ANSIBLE_ROLES_PATH="$bundle/roles" ansible-playbook -i localhost, "$here/remove-check.yml" \
    -e "fixture_root=$fx" -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_nexus"]}' "$@" >"$log" 2>&1 || rc=$?
  case "$expect" in
    refuse-record) [[ $rc -ne 0 ]] && grep -qE 'expected it/ansible target=[^ ]+ \(managed\)' "$log" ;;
    refuse-groups) [[ $rc -ne 0 ]] && grep -qE 'omitted product role\(s\) would (remain live|skip deleting their kept data)' "$log" ;;
    refuse-data-dir) [[ $rc -ne 0 ]] && grep -q 'data directory ownership/provenance check failed' "$log" ;;
    refuse) [[ $rc -ne 0 ]] && grep -q 'Refusing to remove anything' "$log" ;;
    runs) [[ $rc -eq 0 ]] && grep -q 'remove-check: runs=yes' "$log" ;;
    nothing) [[ $rc -eq 0 ]] && grep -q 'remove-check: runs=no' "$log" ;;
  esac || { tail -30 "$log" >&2; die "remove-check $name: expected $expect (exit $rc)"; }
}
marker_in() { # marker_in <dir> <stack> <environment> [managedBy] [target]
  mkdir -p "$fx/$1"
  if [[ -n "${5:-}" ]]; then
    printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "%s", "kind": "KeptData", "managedBy": "%s", "stack": "%s", "target": "%s"}\n' \
      "$3" "${4:-ferrum-bastion}" "$2" "$5" >"$fx/$1/.bastion-kept.json"
  else
    printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "%s", "kind": "KeptData", "managedBy": "%s", "stack": "%s"}\n' \
      "$3" "${4:-ferrum-bastion}" "$2" >"$fx/$1/.bastion-kept.json"
  fi
}
record_file() { # record_file <stack> [target]: the ownership record site.yml writes (Era-1 bindings)
  local fx_real edge_id nexus_id
  mkdir -p "$fx/var-lib-ferrum" "$fx/var-lib-ferrum-nexus"
  fx_real=$(cd "$fx" && pwd -P)
  edge_id="11111111111111111111111111111111"
  nexus_id="22222222222222222222222222222222"
  printf '%s\n' "$edge_id" >"$fx/var-lib-ferrum/.bastion-id"
  printf '%s\n' "$nexus_id" >"$fx/var-lib-ferrum-nexus/.bastion-id"
  python3 - "$fx_real" "$1" "${2:-}" "$edge_id" "$nexus_id" <<'PY'
import json, os, sys
fx_real, stack, target, edge_id, nexus_id = sys.argv[1:6]
edge_real = os.path.join(fx_real, "var-lib-ferrum")
nexus_real = os.path.join(fx_real, "var-lib-ferrum-nexus")
rec = {
    "environment": "ansible",
    "ownership": "managed",
    "stack": stack,
    "dataDirs": {"edge": edge_real, "nexus": nexus_real},
    "dataDirBindings": {
        "edge": {"configured": edge_real, "realpath": edge_real, "id": edge_id, "status": "bound"},
        "nexus": {"configured": nexus_real, "realpath": nexus_real, "id": nexus_id, "status": "bound"},
    },
}
if target:
    rec["target"] = target
open(os.path.join(fx_real, "etc-ferrum", "bastion.json"), "w").write(json.dumps(rec, indent=2, sort_keys=True) + "\n")
PY
}
reset_fixture
record_file it
remove_check recorded runs -e bastion_remove_data=true
grep -q 'dirs=var-lib-ferrum,var-lib-ferrum-nexus' "$work/remove-check-recorded.log" || die "a recorded host may not delete both data directories"
# Changed inventory data paths must be refused before any mutation (both delete-data and keep-data).
mkdir -p "$fx/shared-data"
remove_check recorded-changed-edge-dir refuse-data-dir -e bastion_remove_data=true -e "ferrum_edge_state_dir=$fx/shared-data"
remove_check recorded-changed-edge-dir-keep refuse-data-dir -e bastion_remove_data=false -e "ferrum_edge_state_dir=$fx/shared-data"
remove_check recorded-changed-nexus-dir refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx/shared-data"
# Round-53/54 Sol F1, Sol F2, Sol F6 & Opus F1:
# - redirected parent symlink and same-path replaced directory (missing/wrong .bastion-id) refused;
# - stale dev field in bastion.json does NOT break removal when .bastion-id and realpath match (Opus F1);
# - pending/absent binding refuses removal if a directory now exists, permits if absent (Sol F2/F6);
# - legacy unit path containing a symlinked component is refused without an identity-bearing marker (Sol F1).
fx_real=$(cd "$fx" && pwd -P)
mkdir -p "$fx/tree-a/nexus" "$fx/tree-b/nexus"
ln -sfn "$fx_real/tree-a" "$fx/current"
edge_id="0123456789abcdef0123456789abcdef"
nexus_id="fedcba9876543210fedcba9876543210"
printf '%s\n' "$edge_id" >"$fx/var-lib-ferrum/.bastion-id"
printf '%s\n' "$nexus_id" >"$fx/tree-a/nexus/.bastion-id"
python3 - "$fx_real" "$edge_id" "$nexus_id" <<'PY'
import json, os, sys
fx_real, edge_id, nexus_id = sys.argv[1:4]
edge_real = os.path.join(fx_real, "var-lib-ferrum")
nexus_real = os.path.join(fx_real, "tree-a", "nexus")
rec = {
    "environment": "ansible",
    "ownership": "managed",
    "stack": "it",
    "dataDirs": {"edge": edge_real, "nexus": nexus_real},
    "dataDirBindings": {
        "edge": {"configured": edge_real, "realpath": edge_real, "id": edge_id, "status": "bound", "dev": 999999},
        "nexus": {"configured": os.path.join(fx_real, "current", "nexus"), "realpath": nexus_real, "id": nexus_id, "status": "bound", "dev": 888888},
    },
}
open(os.path.join(fx_real, "etc-ferrum", "bastion.json"), "w").write(json.dumps(rec, indent=2) + "\n")
PY
remove_check symlink-parent-match-and-stale-dev runs -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
ln -sfn "$fx_real/tree-b" "$fx/current"
remove_check symlink-parent-redirected refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
ln -sfn "$fx_real/tree-a" "$fx/current"
mv "$fx/var-lib-ferrum" "$fx/var-lib-ferrum-orig"
mkdir -p "$fx/var-lib-ferrum"
remove_check replaced-dir-missing-id refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
rm -rf "$fx/var-lib-ferrum"
mv "$fx/var-lib-ferrum-orig" "$fx/var-lib-ferrum"
# Pending/absent bindings (Sol F2 & Sol F6):
python3 - "$fx_real" "$edge_id" <<'PY'
import json, os, sys
fx_real, edge_id = sys.argv[1:3]
edge_real = os.path.join(fx_real, "var-lib-ferrum")
nexus_real = os.path.join(fx_real, "var-lib-ferrum-nexus")
rec = {
    "environment": "ansible",
    "ownership": "managed",
    "stack": "it",
    "groups": ["ferrum_edge", "ferrum_nexus"],
    "dataDirs": {"edge": edge_real},
    "dataDirBindings": {
        "edge": {"configured": edge_real, "realpath": edge_real, "id": edge_id, "status": "bound"},
        "nexus": {"configured": nexus_real, "realpath": nexus_real, "id": None, "status": "absent"},
    },
}
open(os.path.join(fx_real, "etc-ferrum", "bastion.json"), "w").write(json.dumps(rec, indent=2) + "\n")
PY
rm -rf "$fx/var-lib-ferrum-nexus"
remove_check absent-binding-permits-missing-dir runs -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_nexus"]}'
mkdir -p "$fx/var-lib-ferrum-nexus"
remove_check absent-binding-refuses-appeared-dir refuse-data-dir -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_nexus"]}'
rm -rf "$fx/var-lib-ferrum-nexus" "$fx/var-lib-ferrum/.bastion-id"
# Legacy bastion.json (no dataDirs): requires non-symlinked installed unit or verified marker provenance.
printf '{"environment": "ansible", "ownership": "managed", "stack": "it"}\n' >"$fx/etc-ferrum/bastion.json"
remove_check legacy-no-provenance refuse-data-dir -e bastion_remove_data=true
mkdir -p "$fx/etc-systemd" "$fx/var-lib-ferrum-nexus"
printf '[Service]\nWorkingDirectory=%s/var-lib-ferrum\n' "$fx_real" >"$fx/etc-systemd/ferrum-edge.service"
printf '[Service]\nExecStart=/usr/bin/docker run --volume %s/current/nexus:/app/data img\n' "$fx_real" >"$fx/etc-systemd/ferrum-nexus.service"
remove_check legacy-symlinked-unit-refused refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
# Round-55 Sol F1: an identity-less kept marker (no id/realpath) must NOT satisfy the symlinked-unit exception;
# only a marker carrying matching realpath AND valid 32-hex id == .bastion-id does.
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it"}\n' \
  >"$fx/tree-a/nexus/.bastion-kept.json"
remove_check legacy-symlinked-unit-idless-marker-refused refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "realpath": "%s/tree-a/nexus", "id": "%s"}\n' \
  "$fx_real" "$nexus_id" >"$fx/tree-a/nexus/.bastion-kept.json"
remove_check legacy-symlinked-unit-id-marker-runs runs -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
rm -f "$fx/tree-a/nexus/.bastion-kept.json"
# Round-58 Sol F2: canonical unit path must NOT bypass strong-marker requirement when configured path traverses a symlink.
printf '[Service]\nExecStart=/usr/bin/docker run --volume %s/tree-a/nexus:/app/data img\n' "$fx_real" >"$fx/etc-systemd/ferrum-nexus.service"
remove_check legacy-symlinked-cfg-canonical-unit-refused refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "realpath": "%s/tree-a/nexus", "id": "%s", "dev": 999999, "ino": 1}\n' \
  "$fx_real" "$nexus_id" >"$fx/tree-a/nexus/.bastion-kept.json"
remove_check legacy-symlinked-cfg-stale-marker-refused refuse-data-dir -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "realpath": "%s/tree-a/nexus", "id": "%s"}\n' \
  "$fx_real" "$nexus_id" >"$fx/tree-a/nexus/.bastion-kept.json"
remove_check legacy-symlinked-cfg-id-marker-runs runs -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/current/nexus"
rm -f "$fx/tree-a/nexus/.bastion-kept.json"
printf '[Service]\nExecStart=/usr/bin/docker run --volume %s/var-lib-ferrum-nexus:/app/data img\n' "$fx_real" >"$fx/etc-systemd/ferrum-nexus.service"
remove_check legacy-unit-provenance runs -e bastion_remove_data=true
grep -q 'dirs=var-lib-ferrum,var-lib-ferrum-nexus' "$work/remove-check-legacy-unit-provenance.log" || die "legacy unit provenance did not authorize recorded dirs"
remove_check legacy-unit-mismatch refuse-data-dir -e bastion_remove_data=true -e "ferrum_edge_state_dir=$fx/shared-data"
# Round-55 Sol F2: Era-3 path-only dataDirs (no dataDirBindings) is unverified without unit/marker provenance.
printf '{"dataDirs": {"edge": "%s/var-lib-ferrum", "nexus": "%s/var-lib-ferrum-nexus"}, "environment": "ansible", "ownership": "managed", "stack": "it"}\n' \
  "$fx_real" "$fx_real" >"$fx/etc-ferrum/bastion.json"
remove_check era3-path-only-unit-runs runs -e bastion_remove_data=true
rm -rf "$fx/etc-systemd"
remove_check era3-path-only-no-provenance-refused refuse-data-dir -e bastion_remove_data=true
# Round-57 Sol F2: Era-3 without unit must refuse a stale kept marker with mismatched dev/ino.
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "dev": 999999, "ino": 1}\n' \
  >"$fx/var-lib-ferrum/.bastion-kept.json"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "dev": 999999, "ino": 2}\n' \
  >"$fx/var-lib-ferrum-nexus/.bastion-kept.json"
remove_check era3-stale-marker-dev-ino-refused refuse-data-dir -e bastion_remove_data=true
rm -f "$fx/var-lib-ferrum/.bastion-kept.json" "$fx/var-lib-ferrum-nexus/.bastion-kept.json"
# Round-55 Sol F6: Era-2 {dev, ino} binding authorizes when live (dev, ino) matches and refuses on mismatch.
python3 - "$fx_real" <<'PY'
import json, os, sys
fx_real = sys.argv[1]
edge_real = os.path.join(fx_real, "var-lib-ferrum")
nexus_real = os.path.join(fx_real, "var-lib-ferrum-nexus")
es, ns = os.stat(edge_real), os.stat(nexus_real)
rec = {
    "environment": "ansible",
    "ownership": "managed",
    "stack": "it",
    "dataDirs": {"edge": edge_real, "nexus": nexus_real},
    "dataDirBindings": {
        "edge": {"configured": edge_real, "realpath": edge_real, "dev": es.st_dev, "ino": es.st_ino},
        "nexus": {"configured": nexus_real, "realpath": nexus_real, "dev": ns.st_dev, "ino": ns.st_ino},
    },
}
open(os.path.join(fx_real, "etc-ferrum", "bastion.json"), "w").write(json.dumps(rec, indent=2) + "\n")
PY
remove_check era2-dev-ino-match-runs runs -e bastion_remove_data=true
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
rec = json.load(open(p))
rec["dataDirBindings"]["edge"]["ino"] += 1
open(p, "w").write(json.dumps(rec, indent=2) + "\n")
PY
remove_check era2-dev-ino-mismatch-refused refuse-data-dir -e bastion_remove_data=true
# Round-56 Sol F5: Era-2 device mismatch must be refused even when ino AND a non-symlinked unit match.
mkdir -p "$fx/etc-systemd"
printf '[Service]\nWorkingDirectory=%s/var-lib-ferrum\n' "$fx_real" >"$fx/etc-systemd/ferrum-edge.service"
printf '[Service]\nExecStart=/usr/bin/docker run --volume %s/var-lib-ferrum-nexus:/app/data img\n' "$fx_real" >"$fx/etc-systemd/ferrum-nexus.service"
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
rec = json.load(open(p))
es = os.stat(os.path.join(sys.argv[1], "var-lib-ferrum"))
rec["dataDirBindings"]["edge"]["ino"] = es.st_ino
rec["dataDirBindings"]["edge"]["dev"] = es.st_dev + 99
open(p, "w").write(json.dumps(rec, indent=2) + "\n")
PY
remove_check era2-dev-mismatch-even-with-unit-refused refuse-data-dir -e bastion_remove_data=true
# Round-58 Sol F6: absent Era-2 {dev, ino} directory must be refused (offline volume), not marked absent.
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
rec = json.load(open(p))
es = os.stat(os.path.join(sys.argv[1], "var-lib-ferrum"))
rec["dataDirBindings"]["edge"]["dev"] = es.st_dev
rec["dataDirBindings"]["edge"]["ino"] = es.st_ino
open(p, "w").write(json.dumps(rec, indent=2) + "\n")
PY
rm -rf "$fx/var-lib-ferrum-nexus"
remove_check era2-absent-dir-refused refuse-data-dir -e bastion_remove_data=true
rm -rf "$fx/etc-systemd" "$fx/shared-data" "$fx/var-lib-ferrum-nexus" "$fx/tree-a" "$fx/tree-b" "$fx/current"
record_file it
remove_check recorded-legacy-other-host refuse-record -e bastion_remove_data=true -e bastion_target=vm-a -e '{"bastion_adopt_legacy_target_hosts": ["other-host"]}'
remove_check recorded-legacy-same-host runs -e bastion_remove_data=true -e bastion_target=vm-a -e '{"bastion_adopt_legacy_target_hosts": ["localhost"]}'
record_file it vm-a
remove_check recorded-other-target refuse-record -e bastion_remove_data=true -e bastion_target=vm-b
remove_check recorded-targeted-untargeted refuse-record -e bastion_remove_data=true
remove_check recorded-same-target runs -e bastion_remove_data=true -e bastion_target=vm-a
printf '{"environment": "ansible", "groups": ["ferrum_edge", "ferrum_foundry"], "ownership": "managed", "stack": "it"}\n' >"$fx/etc-ferrum/bastion.json"
remove_check recorded-missing-role refuse-groups -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_foundry"]}'
# Round-57 Sol F3, Sol F4, Sol F7:
# - Adding ferrum_foundry to an Edge-only recorded host must NOT authorize foundry removal;
# - A recorded Nexus binding without ferrum_nexus in groups must still require ferrum_nexus in inventory;
# - An absent directory for a finalized bound binding is refused (offline volume), while status=deleted is allowed.
record_file it
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
r = json.load(open(p))
r["groups"] = ["ferrum_edge"]
r["dataDirs"].pop("nexus", None)
r["dataDirBindings"].pop("nexus", None)
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check recorded-extra-unmanaged-foundry runs -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_foundry"]}'
grep -q 'auth=edge"' "$work/remove-check-recorded-extra-unmanaged-foundry.log" || die "adding ferrum_foundry to Edge-only host must not authorize foundry removal"
record_file it
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
r = json.load(open(p))
r["groups"] = ["ferrum_edge"]
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check recorded-binding-missing-group refuse-groups -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge"]}'
record_file it
rm -rf "$fx/var-lib-ferrum-nexus"
remove_check bound-absent-dir-refused refuse-data-dir -e bastion_remove_data=true
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
r = json.load(open(p))
r["dataDirs"].pop("nexus", None)
r["dataDirBindings"]["nexus"] = {"configured": r["dataDirBindings"]["nexus"]["configured"], "realpath": r["dataDirBindings"]["nexus"]["realpath"], "id": None, "status": "deleted"}
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check deleted-absent-dir-runs runs -e bastion_remove_data=true
# Round-58 Sol F1 & F7: via=="empty" binding resume must refuse restored data and accept only the
# journaled regular stage_file on the matching (dev, ino) directory.
mkdir -p "$fx/var-lib-ferrum-nexus"
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
n = os.path.join(sys.argv[1], "var-lib-ferrum-nexus")
ns = os.stat(n)
r = json.load(open(p))
r["dataDirs"]["nexus"] = n
r["dataDirBindings"]["nexus"] = {
    "configured": n,
    "realpath": n,
    "id": "cccccccccccccccccccccccccccccccc",
    "status": "binding",
    "dev": ns.st_dev,
    "ino": ns.st_ino,
    "via": "empty",
    "stage_file": ".bastion-id.tmp.0123456789abcdef",
}
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
touch "$fx/var-lib-ferrum-nexus/restored.db"
remove_check empty-binding-restored-file-refused refuse-data-dir -e bastion_remove_data=true
rm -f "$fx/var-lib-ferrum-nexus/restored.db"
touch "$fx/var-lib-ferrum-nexus/.bastion-id.tmp.0123456789abcdef"
remove_check empty-binding-stage-file-runs runs -e bastion_remove_data=true
rm -f "$fx/var-lib-ferrum-nexus/.bastion-id.tmp.0123456789abcdef"
# Round-58 Sol F4: two-product Era-4 transition where Edge is already bound and Nexus is still pre-token binding.
mkdir -p "$fx/etc-systemd"
printf '[Service]\nExecStart=/usr/bin/docker run --volume %s/var-lib-ferrum-nexus:/app/data img\n' "$fx_real" >"$fx/etc-systemd/ferrum-nexus.service"
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
r = json.load(open(p))
r["dataDirBindings"]["nexus"]["via"] = "legacy_unit"
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check era4-two-product-resume runs -e bastion_remove_data=true
rm -rf "$fx/etc-systemd"
# Round-58/59 Sol F5 & F6 (recorded host): status=="deleting" records backing parent_dev/parent_ino,
# refuses keep-data removal (even when dir is absent), refuses absent dir when parent identity does
# not match (offline volume), allows empty matching-inode dir and absent dir with matching parent_dev/ino.
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
n = os.path.join(sys.argv[1], "var-lib-ferrum-nexus")
ns = os.stat(n)
ps = os.stat(os.path.dirname(n))
r = json.load(open(p))
r["dataDirBindings"]["nexus"] = {
    "configured": n,
    "realpath": n,
    "id": None,
    "status": "deleting",
    "dev": ns.st_dev,
    "ino": ns.st_ino,
    "parent_dev": ps.st_dev,
    "parent_ino": ps.st_ino,
}
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check deleting-empty-dir-runs runs -e bastion_remove_data=true
remove_check deleting-keep-data-refused refuse-data-dir
touch "$fx/var-lib-ferrum-nexus/restored.db"
remove_check deleting-nonempty-dir-refused refuse-data-dir -e bastion_remove_data=true
rm -rf "$fx/var-lib-ferrum-nexus"
remove_check deleting-absent-keep-data-refused refuse-data-dir
remove_check deleting-absent-dir-runs runs -e bastion_remove_data=true
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
r = json.load(open(p))
r["dataDirBindings"]["nexus"]["parent_dev"] += 99
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check deleting-absent-offline-parent-refused refuse-data-dir -e bastion_remove_data=true
# Round-59 Sol F3 / Opus F1: a pending dataDirBinding without the product group in groups must NOT
# authorize product service/file removal.
record_file it
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
n = os.path.join(sys.argv[1], "var-lib-ferrum-nexus")
r = json.load(open(p))
r["groups"] = ["ferrum_edge"]
r["dataDirs"].pop("nexus", None)
r["dataDirBindings"]["nexus"] = {"configured": n, "realpath": n, "id": None, "status": "pending"}
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
rm -rf "$fx/var-lib-ferrum-nexus"
remove_check pending-without-group-no-auth runs -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_nexus"]}'
grep -q 'auth=edge"' "$work/remove-check-pending-without-group-no-auth.log" || die "pending binding without group must not authorize nexus removal"
# Round-60 Sol F3: a legacy 2066138-era record with BOTH ferrum_nexus in groups AND status=pending
# must NOT authorize Nexus removal, and MUST refuse when an independent Nexus unit/env exists.
record_file it
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", "bastion.json")
n = os.path.join(sys.argv[1], "var-lib-ferrum-nexus")
r = json.load(open(p))
r["groups"] = ["ferrum_edge", "ferrum_nexus"]
r["dataDirs"].pop("nexus", None)
r["dataDirBindings"]["nexus"] = {"configured": n, "realpath": n, "id": None, "status": "pending"}
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
rm -rf "$fx/var-lib-ferrum-nexus"
remove_check pending-with-group-clean-no-auth runs -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_nexus"]}'
grep -q 'auth=edge"' "$work/remove-check-pending-with-group-clean-no-auth.log" || die "legacy group+pending binding must not authorize nexus removal"
printf '[Service]\nExecStart=/usr/bin/docker run --volume /srv/nexus:/app/data img\n' >"$fx/ferrum-nexus.service"
printf 'NEXUS_SECRET_KEY=independent\n' >"$fx/etc-ferrum/ferrum-nexus.env"
remove_check pending-with-group-and-unit-refused refuse-data-dir -e '{"ferrum_host_groups": ["ferrum_edge", "ferrum_nexus"]}' -e "ferrum_host_nexus_unit_path=$fx/ferrum-nexus.service"
rm -f "$fx/ferrum-nexus.service" "$fx/etc-ferrum/ferrum-nexus.env"
# Round-58 Sol F3: modern record with groups: [] must NOT fall back to authorizing Foundry.
printf '{"dataDirBindings": {}, "dataDirs": {}, "environment": "ansible", "groups": [], "ownership": "managed", "stack": "it"}\n' \
  >"$fx/etc-ferrum/bastion.json"
remove_check empty-groups-no-foundry-auth runs -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_foundry"]}'
grep -q 'auth="' "$work/remove-check-empty-groups-no-foundry-auth.log" || die "modern groups: [] must not authorize Foundry removal"
record_file other-stack
remove_check recorded-other refuse-record -e bastion_remove_data=true
reset_fixture
marker_in var-lib-ferrum it ansible
touch "$fx/var-lib-ferrum/ferrum.db"
remove_check kept runs -e bastion_remove_data=true
grep -q 'dirs=var-lib-ferrum ' "$work/remove-check-kept.log" || die "kept data: wrong directories to delete"
remove_check kept-without-delete-data nothing
marker_in var-lib-ferrum it ansible ferrum-bastion vm-a
remove_check kept-other-target refuse -e bastion_remove_data=true -e bastion_target=vm-b
remove_check kept-same-target runs -e bastion_remove_data=true -e bastion_target=vm-a
marker_in var-lib-ferrum it ansible
marker_in var-lib-ferrum-nexus it ansible
remove_check kept-both runs -e bastion_remove_data=true
grep -q 'dirs=var-lib-ferrum,var-lib-ferrum-nexus' "$work/remove-check-kept-both.log" || die "kept data: wrong directories to delete"
# Round-56 Sol F12: recordless delete-data must refuse when a kept data dir's product group is omitted.
remove_check kept-missing-product-group refuse-groups -e bastion_remove_data=true -e '{"ferrum_host_groups": ["ferrum_edge"]}'
# Round-56 Sol F1: recordless removal refuses symlinked .bastion-kept.json, symlinked parent with
# identity-less marker, or dev/ino mismatch; accepts symlinked parent only with matching realpath + id.
mkdir -p "$fx/kept-tree/nexus"
ln -sfn "$fx_real/kept-tree" "$fx/kept-link"
kept_nid="abcdef0123456789abcdef0123456789"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it"}\n' \
  >"$fx/kept-tree/nexus/.bastion-kept.json"
remove_check kept-symlink-parent-idless-refused refuse -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/kept-link/nexus"
printf '%s\n' "$kept_nid" >"$fx/kept-tree/nexus/.bastion-id"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "realpath": "%s/kept-tree/nexus", "id": "%s"}\n' \
  "$fx_real" "$kept_nid" >"$fx/kept-tree/nexus/.bastion-kept.json"
remove_check kept-symlink-parent-id-runs runs -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/kept-link/nexus"
rm -f "$fx/kept-tree/nexus/.bastion-kept.json"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "realpath": "%s/kept-tree/nexus", "id": "%s"}\n' \
  "$fx_real" "$kept_nid" >"$fx/ext-marker.json"
ln -s "$fx_real/ext-marker.json" "$fx/kept-tree/nexus/.bastion-kept.json"
remove_check kept-symlink-marker-refused refuse -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/kept-link/nexus"
rm -f "$fx/kept-tree/nexus/.bastion-kept.json" "$fx/ext-marker.json" "$fx/kept-tree/nexus/.bastion-id"
printf '{"apiVersion": "bastion.ferrumedge.com/v1alpha1", "environment": "ansible", "kind": "KeptData", "managedBy": "ferrum-bastion", "stack": "it", "dev": 999999, "ino": 1}\n' \
  >"$fx/kept-tree/nexus/.bastion-kept.json"
remove_check kept-dev-ino-mismatch-refused refuse -e bastion_remove_data=true -e "ferrum_nexus_data_dir=$fx_real/kept-tree/nexus"
rm -rf "$fx/kept-tree" "$fx/kept-link"
rm -f "$fx/var-lib-ferrum-nexus/.bastion-kept.json"
remove_check kept-and-unmarked refuse -e bastion_remove_data=true
grep -qF "$fx/var-lib-ferrum-nexus" "$work/remove-check-kept-and-unmarked.log" || die "the refusal does not name the unmarked directory"
rm -rf "$fx/var-lib-ferrum-nexus"
marker_in var-lib-ferrum other-stack ansible
remove_check kept-by-other-stack refuse -e bastion_remove_data=true
marker_in var-lib-ferrum it ansible someone-else
remove_check marker-not-bastion refuse -e bastion_remove_data=true
rm -f "$fx/var-lib-ferrum/.bastion-kept.json"
remove_check unmarked refuse -e bastion_remove_data=true
marker_in var-lib-ferrum it ansible
mkdir -p "$fx/usr-local-bin"
touch "$fx/usr-local-bin/ferrum-edge"
remove_check kept-beside-an-install refuse -e bastion_remove_data=true
grep -qF "$fx/usr-local-bin/ferrum-edge" "$work/remove-check-kept-beside-an-install.log" || die "the refusal does not name the binary"
rm -rf "$fx/usr-local-bin"
remove_check kept-beside-a-unit refuse -e bastion_remove_data=true -e "$(unit ferrum-edge.service running enabled)"
rm -rf "$fx/var-lib-ferrum"
remove_check nothing-left nothing -e bastion_remove_data=true
# Round-58/59 Sol F5 & F6 (recordless host): validated .bastion-deleting-edge.json receipt with
# backing parent_dev/parent_ino reconciles empty matching-inode dir and absent dir only when parent
# matches; leftover regular .bastion-deleting-edge.json.tmp is recovered only when kept proof holds.
mkdir -p "$fx/etc-ferrum" "$fx/var-lib-ferrum"
python3 - "$fx_real" <<'PY'
import json, os, sys
fx_real = sys.argv[1]
edge_real = os.path.join(fx_real, "var-lib-ferrum")
st = os.stat(edge_real)
ps = os.stat(os.path.dirname(edge_real))
receipt = {
    "apiVersion": "bastion.ferrumedge.com/v1alpha1",
    "kind": "DeletingData",
    "managedBy": "ferrum-bastion",
    "stack": "it",
    "environment": "ansible",
    "target": "",
    "product": "edge",
    "configured": edge_real,
    "realpath": edge_real,
    "dev": st.st_dev,
    "ino": st.st_ino,
    "parent_dev": ps.st_dev,
    "parent_ino": ps.st_ino,
}
open(os.path.join(fx_real, "etc-ferrum", ".bastion-deleting-edge.json"), "w").write(json.dumps(receipt, indent=2) + "\n")
PY
remove_check recordless-deleting-receipt-runs runs -e bastion_remove_data=true
remove_check recordless-deleting-receipt-keep-refused refuse
rmdir "$fx/var-lib-ferrum"
remove_check recordless-deleting-receipt-absent-runs runs -e bastion_remove_data=true
python3 - "$fx_real" <<'PY'
import json, os, sys
p = os.path.join(sys.argv[1], "etc-ferrum", ".bastion-deleting-edge.json")
r = json.load(open(p))
r["parent_dev"] += 99
open(p, "w").write(json.dumps(r, indent=2) + "\n")
PY
remove_check recordless-deleting-receipt-offline-parent-refused refuse -e bastion_remove_data=true
rm -f "$fx/etc-ferrum/.bastion-deleting-edge.json"
mkdir -p "$fx/var-lib-ferrum"
marker_in var-lib-ferrum it ansible
printf '{"partial":\n' >"$fx/etc-ferrum/.bastion-deleting-edge.json.tmp"
remove_check recordless-deleting-tmp-with-kept-runs runs -e bastion_remove_data=true
rm -f "$fx/etc-ferrum/.bastion-deleting-edge.json.tmp"
ln -s /tmp/nonexistent "$fx/etc-ferrum/.bastion-deleting-edge.json.tmp"
remove_check recordless-deleting-tmp-symlink-refused refuse -e bastion_remove_data=true
rm -f "$fx/etc-ferrum/.bastion-deleting-edge.json.tmp" "$fx/var-lib-ferrum/.bastion-kept.json"
printf '{"partial":\n' >"$fx/etc-ferrum/.bastion-deleting-edge.json.tmp"
remove_check recordless-deleting-tmp-without-kept-refused refuse -e bastion_remove_data=true
rm -rf "$fx/etc-ferrum" "$fx/var-lib-ferrum"
record "ferrum_host's removal check: a recorded host of this stack/target with matching dataDirs/.bastion-id bindings (stale dev tolerated; Era-2 dev/ino verified strictly without cross-device unit fallback and offline Era-2 dir refused; another stack's, target's, changed dataDirs, redirected parent symlink, replaced directory, appeared dir on absent/pending binding, legacy group+pending ambiguity refusal and non-auth exclusion, absent dir on finalized bound binding vs status=deleted/deleting retry with backing parent_dev/parent_ino verification, empty-binding restored-file refusal vs journaled stage_file resume, two-product Era-4 binding resume, per-product authorization excluding unrecorded groups and modern groups:[], binding-level group coverage, symlinked legacy unit or configured path with/without id-bearing marker, Era-3 path-only without provenance or with stale marker dev/ino, or legacy record without provenance handled); without a record, only data whose every directory carries a descriptor-verified marker or deletion-in-progress receipt (and recoverable regular .tmp only beside verified kept proof) of this stack/target (refusing symlinked markers/.tmp, offline parent receipts, identity-less markers under symlinked parents, dev/ino mismatches, and omitted product groups), with nothing else installed; nothing to do without bastion_remove_data or once nothing is left (72 scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# ferrum_edge's container mounts on SELinux hosts (issue #9), on the controller: the validation
# candidate, the resources document and the state directory get a private label (`Z`) only when
# the host reports SELinux enabled; other hosts keep the unlabeled mounts and an unchanged unit.
t0=$(now)
ANSIBLE_ROLES_PATH="$bundle/roles" ansible-playbook -i localhost, "$here/selinux-mounts.yml" \
  -e "{\"unit_out\": \"$work/selinux-unit.service\"}" \
  >"$work/selinux-mounts.log" 2>&1 || { tail -30 "$work/selinux-mounts.log" >&2; die "selinux-mounts"; }
grep -q 'selinux-mounts: ok (8 scenarios)' "$work/selinux-mounts.log" || die "selinux-mounts: scenarios did not all run"
# The rendered unit's own start-time check (ExecStartPre awk, systemd's $$ unescaped), run against
# fixture mount tables in place of /proc/self/mountinfo.
awk_line=$(grep '^ExecStartPre=/usr/bin/awk ' "$work/selinux-unit.service") || die "selinux-mounts: no start-time mount check"
awk_cmd=${awk_line#ExecStartPre=}
awk_cmd=${awk_cmd//\$\$/\$}
awk_cmd=${awk_cmd% /proc/self/mountinfo}
start_check() { # start_check <name> <0|1> <mountinfo lines...>
  local name=$1 expect=$2 rc=0
  shift 2
  printf '%s\n' "$@" >"$work/mountinfo-$name"
  eval "$awk_cmd \"\$work/mountinfo-\$name\"" >/dev/null 2>"$work/start-check-$name.log" || rc=$?
  [[ $rc -eq $expect ]] || die "start-time mount check $name: expected exit $expect, got $rc"
}
root_line='22 1 253:0 / / rw,relatime shared:1 - xfs /dev/vda3 rw'
start_check plain 0 "$root_line"
start_check volume-at-state-dir 0 "$root_line" '30 22 253:0 / /var/lib/ferrum rw shared:2 - xfs /dev/vdb rw'
start_check sibling 0 "$root_line" '30 22 253:0 / /var/lib/ferrum-nexus rw shared:2 - xfs /dev/vdb rw'
start_check nested 1 "$root_line" '31 22 253:0 /srv /var/lib/ferrum/shared rw shared:3 - xfs /dev/vdc rw'
start_check nested-escaped 1 "$root_line" '31 22 253:0 /srv /var/lib/ferrum/shared\040data rw shared:3 - xfs /dev/vdc rw'
grep -qF '/var/lib/ferrum/shared is mounted inside it' "$work/start-check-nested.log" || die "start-time mount check does not name the nested mount"
# The rendered start-time identity check (ExecStartPre /bin/sh, systemd's $$ and %% unescaped), run
# with fixture paths, identity hash and file name in place of the rendered ones (sha256sum from
# PATH: /usr/bin/sha256sum is GNU coreutils' path on the target).
sh_line=$(grep '^ExecStartPre=/bin/sh -c .r=' "$work/selinux-unit.service") || die "selinux-mounts: no start-time identity check"
sh_cmd=${sh_line#ExecStartPre=}
sh_cmd=${sh_cmd//\$\$/\$}
pct='%%'
sh_cmd=${sh_cmd//"$pct"/%}
sh_cmd=${sh_cmd% /var/lib/ferrum /var/lib/ferrum *}
[[ $sh_cmd == *"' ferrum-edge" ]] || die "selinux-mounts: unexpected start-time identity check: $sh_line"
sha256=$(command -v sha256sum || command -v /sbin/sha256sum) || die "selinux-mounts: sha256sum not found"
sh_cmd=${sh_cmd//\/usr\/bin\/sha256sum/$sha256}
er=$(mktemp -d "${TMPDIR:-/tmp}/bastion-edge-start.XXXXXX")
er_real=$(cd "$er" && pwd -P)
mkdir "$er/a" "$er/b" "$er/empty" && ln -s "$er_real/a" "$er/link"
id_a=0123456789abcdef0123456789abcdef
printf '%s\n' "$id_a" >"$er/a/.bastion-id"
printf '%s\n' fedcba9876543210fedcba9876543210 >"$er/b/.bastion-id"
hash_a=$(printf '%s' "$id_a" | "$sha256") && hash_a=${hash_a%% *}
resolve_check() { # resolve_check <name> <0|1> <configured> <resolved> [hash] [id file]
  local name=$1 expect=$2 rc=0
  set -- "$3" "$4" "${5:-$hash_a}" "${6:-.bastion-id}"
  eval "$sh_cmd \"\$1\" \"\$2\" \"\$3\" \"\$4\"" >/dev/null 2>"$work/resolve-check-$name.log" || rc=$?
  [[ $rc -eq $expect ]] || die "start-time identity check $name: expected exit $expect, got $rc"
}
resolve_check unchanged 0 "$er_real/a" "$er_real/a"
resolve_check symlinked-parent-unchanged 0 "$er_real/link" "$er_real/a"
resolve_check other-identity 1 "$er_real/b" "$er_real/b"
grep -qF "$er_real/b: its .bastion-id is not the one recorded" "$work/resolve-check-other-identity.log" || die "start-time identity check does not name the directory"
resolve_check no-identity 1 "$er_real/empty" "$er_real/empty"
# Whitespace around the token is ignored (as ferrum_host reads it); anything else is refused.
printf '  %s \n\n' "$id_a" >"$er/empty/.bastion-id"
resolve_check identity-with-whitespace 0 "$er_real/empty" "$er_real/empty"
printf '%sx\n' "$id_a" >"$er/empty/.bastion-id"
resolve_check identity-with-trailing-garbage 1 "$er_real/empty" "$er_real/empty"
printf '%s\n' "$id_a" >"$er/empty/.custom-id"
resolve_check custom-identity-file 0 "$er_real/empty" "$er_real/empty" "$hash_a" .custom-id
rm -f "$er/empty/.bastion-id"
ln -s "$er_real/a/.bastion-id" "$er/empty/.bastion-id"
resolve_check symlinked-identity 1 "$er_real/empty" "$er_real/empty"
ln -sfn "$er_real/b" "$er/link"
resolve_check symlinked-parent-redirected 1 "$er_real/link" "$er_real/a"
grep -qF "resolves to $er_real/b, not $er_real/a" "$work/resolve-check-symlinked-parent-redirected.log" || die "start-time identity check does not name the new target"
# The rendered resources check: a regular file, not a symlink to one, a directory or nothing.
res_line=$(grep '^ExecStartPre=/bin/sh -c .\[ -f ' "$work/selinux-unit.service") || die "selinux-mounts: no start-time resources check"
res_cmd=${res_line#ExecStartPre=}
res_cmd=${res_cmd//\$\$/\$}
res_cmd=${res_cmd% /etc/ferrum/resources.yaml /etc/ferrum/resources.yaml}
[[ $res_cmd == *"' ferrum-edge" ]] || die "selinux-mounts: unexpected start-time resources check: $res_line"
resources_check() { # resources_check <name> <0|1> <path> [resolved]
  local name=$1 expect=$2 rc=0
  set -- "$3" "${4:-$3}"
  eval "$res_cmd \"\$1\" \"\$2\"" >/dev/null 2>"$work/resources-check-$name.log" || rc=$?
  [[ $rc -eq $expect ]] || die "start-time resources check $name: expected exit $expect, got $rc"
}
resources_check regular-file 0 "$er_real/a/.bastion-id"
resources_check symlink-to-file 1 "$er_real/empty/.bastion-id"
resources_check directory 1 "$er_real/a"
resources_check missing 1 "$er_real/a/missing.yaml"
# A symlinked parent: accepted while it resolves where the role checked it, refused once redirected.
ln -sfn "$er_real/a" "$er/link"
resources_check symlinked-parent-unchanged 0 "$er_real/link/.bastion-id" "$er_real/a/.bastion-id"
ln -sfn "$er_real/b" "$er/link"
resources_check symlinked-parent-redirected 1 "$er_real/link/.bastion-id" "$er_real/a/.bastion-id"
grep -qF "resolves to $er_real/b/.bastion-id" "$work/resources-check-symlinked-parent-redirected.log" || die "start-time resources check does not name the new target"
rm -rf -- "$er"
record "ferrum_edge container mounts: private SELinux label on the validation candidate, resources document and state directory when SELinux is enabled (enforcing, permissive), with start-time checks that the state directory still resolves to the checked path and holds the recorded identity (unchanged, symlinked parent, other, missing, whitespace-padded, trailing-garbage, custom-named and symlinked identity file, redirected parent executed), has no nested mounts (normalized state path; plain, volume, sibling, nested and escaped mount tables executed), and that the resources document is a regular file where the role checked it (regular, symlinked, directory, missing, symlinked parent unchanged and redirected executed); the labeled unit is the unlabeled one plus those lines; unlabeled and without SELinux lines when disabled, without the selinux library or without the fact; the identity file follows ferrum_host_dir_id_file (8 render scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# ferrum_edge's check before that relabeling (tasks/selinux_paths.yml), on the controller against
# fixture paths and a fixture mount table: the state directory must be a real directory with a
# plain name, without nested mounts and apart from every Nexus data directory the host knows of,
# and the resources path must name a file outside them. The fixtures live under TMPDIR because the
# checkout's own path may contain characters the check refuses.
t0=$(now)
sp=$(mktemp -d "${TMPDIR:-/tmp}/bastion-selinux-paths.XXXXXX")
# The configured Nexus data directory counts only where Nexus runs: localhost is a Nexus host here
# unless a scenario sets sp_inv to the Edge-only inventory.
printf '[ferrum_edge]\nlocalhost\n[ferrum_nexus]\nlocalhost\n' >"$sp/inv-nexus.ini"
printf '[ferrum_edge]\nlocalhost\n' >"$sp/inv-edge.ini"
selinux_paths() { # selinux_paths <name> <pass|refuse|fail> [ansible-playbook args...]
  local name=$1 expect=$2 rc=0 log="$work/selinux-paths-$1.log"
  shift 2
  ANSIBLE_ROLES_PATH="$bundle/roles" ansible-playbook -i "${sp_inv:-$sp/inv-nexus.ini}" "$here/selinux-paths.yml" \
    -e "ferrum_edge_state_dir=$sp/var-lib-ferrum" -e "ferrum_edge_resources_path=$sp/etc-ferrum/resources.yaml" \
    -e "ferrum_edge_mountinfo_path=$sp/mountinfo" -e "ferrum_edge_host_record_path=$sp/bastion.json" \
    -e "ferrum_edge_nexus_unit_path=$sp/ferrum-nexus.service" "$@" >"$log" 2>&1 || rc=$?
  case "$expect" in
    pass) [[ $rc -eq 0 ]] && grep -q 'selinux-paths: pass' "$log" ;;
    refuse) [[ $rc -ne 0 ]] && grep -q 'Refusing: the state directory must be a' "$log" ;;
    fail) [[ $rc -ne 0 ]] && ! grep -q 'selinux-paths: pass' "$log" ;;
  esac || { tail -30 "$log" >&2; die "selinux-paths $name: expected $expect (exit $rc)"; }
}
mkdir -p "$sp/var-lib-ferrum" "$sp/etc-ferrum" "$sp/shared" "$sp/var lib ferrum"
sp_real=$(cd "$sp" && pwd -P)
printf '22 1 253:0 / / rw,relatime shared:1 - xfs /dev/vda3 rw\n' >"$sp/mountinfo"
selinux_paths fresh pass
touch "$sp/etc-ferrum/resources.yaml"
selinux_paths existing-document pass
printf '30 22 253:16 / %s/var-lib-ferrum rw,relatime shared:2 - xfs /dev/vdb rw\n' "$sp_real" >>"$sp/mountinfo"
selinux_paths state-dir-is-a-mount pass # a dedicated volume at the state directory itself
printf '31 30 253:32 /srv %s/var-lib-ferrum/shared\\040data rw,relatime shared:3 - xfs /dev/vdc rw\n' "$sp_real" >>"$sp/mountinfo"
selinux_paths nested-mount refuse
grep -qF "$sp_real/var-lib-ferrum/shared" "$work/selinux-paths-nested-mount.log" || die "the refusal does not name the nested mount"
head -2 "$sp/mountinfo" >"$sp/mountinfo.tmp" && mv "$sp/mountinfo.tmp" "$sp/mountinfo"
selinux_paths resources-trailing-slash refuse -e "ferrum_edge_resources_path=$sp/etc-ferrum/"
selinux_paths resources-directory refuse -e "ferrum_edge_resources_path=$sp/etc-ferrum"
ln -s "$sp/etc-ferrum" "$sp/etc-link"
selinux_paths resources-symlink-to-directory refuse -e "ferrum_edge_resources_path=$sp/etc-link"
ln -s "$sp/shared" "$sp/state-link"
selinux_paths state-dir-symlink refuse -e "ferrum_edge_state_dir=$sp/state-link"
selinux_paths state-dir-symlink-not-file-mode refuse -e "ferrum_edge_state_dir=$sp/state-link" -e ferrum_edge_mode=database
selinux_paths resources-directory-not-file-mode pass -e "ferrum_edge_resources_path=$sp/etc-ferrum" -e ferrum_edge_mode=database
selinux_paths state-dir-with-space refuse -e "{\"ferrum_edge_state_dir\": \"$sp/var lib ferrum\"}"
selinux_paths nexus-data-in-state-dir refuse -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum/nexus"
selinux_paths state-dir-in-nexus-data refuse -e "ferrum_nexus_data_dir=$sp_real"
selinux_paths nexus-data-beside-state-dir pass -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum-nexus"
selinux_paths state-dir-is-root refuse -e ferrum_edge_state_dir=/
selinux_paths state-dir-with-newline refuse -e "{\"ferrum_edge_state_dir\": \"$sp/var-lib-ferrum\\n\"}"
ln -s "$sp/var-lib-ferrum" "$sp/state-parent-link"
selinux_paths nexus-overlap-via-symlinked-parent refuse -e "ferrum_nexus_data_dir=$sp_real/state-parent-link/nexus"
selinux_paths resources-in-nexus-data refuse -e "ferrum_nexus_data_dir=$sp_real/etc-ferrum"
selinux_paths resources-in-nexus-data-not-file-mode pass -e "ferrum_nexus_data_dir=$sp_real/etc-ferrum" -e ferrum_edge_mode=database
# Nexus configured for other hosts only: not compared on an Edge-only host.
sp_inv="$sp/inv-edge.ini" selinux_paths resources-in-nexus-data-of-other-host pass -e "ferrum_nexus_data_dir=$sp_real/etc-ferrum"
sp_inv="$sp/inv-edge.ini" selinux_paths state-dir-in-nexus-data-of-other-host pass -e "ferrum_nexus_data_dir=$sp_real"
# A symlink at the resources path is replaced by a regular file where it stands, inside Nexus here.
mkdir "$sp/nexus-cfg" && touch "$sp/outside.yaml" && ln -s "$sp_real/outside.yaml" "$sp/nexus-cfg/resources.yaml"
selinux_paths resources-symlink-out-of-nexus-data refuse -e "ferrum_nexus_data_dir=$sp_real/nexus-cfg" -e "ferrum_edge_resources_path=$sp_real/nexus-cfg/resources.yaml"
touch "$sp/nexus-cfg/real.yaml" && ln -s "$sp_real/nexus-cfg/real.yaml" "$sp/etc-ferrum/link.yaml"
selinux_paths resources-symlink-into-nexus-data refuse -e "ferrum_nexus_data_dir=$sp_real/nexus-cfg" -e "ferrum_edge_resources_path=$sp_real/etc-ferrum/link.yaml"
rm -f "$sp/etc-ferrum/link.yaml"
# The identity file name goes into the unit's start check: refused before ferrum_host writes it.
selinux_paths id-file-with-space refuse -e '{"ferrum_host_dir_id_file": "bastion id"}'
selinux_paths id-file-dot-dot refuse -e ferrum_host_dir_id_file=..
selinux_paths id-file-custom pass -e ferrum_host_dir_id_file=.custom-id
# The resources document goes into the unit unquoted: a plain name where it resolves, too.
mkdir "$sp/spaced cfg" && ln -s "$sp_real/spaced cfg" "$sp/cfg-link"
selinux_paths resources-resolves-to-spaced-dir refuse -e "ferrum_edge_resources_path=$sp_real/cfg-link/resources.yaml"
selinux_paths resources-resolves-to-spaced-dir-not-file-mode pass -e "ferrum_edge_resources_path=$sp_real/cfg-link/resources.yaml" -e ferrum_edge_mode=database
# The resources document must not replace the state directory or its identity file.
selinux_paths resources-is-identity-file refuse -e "ferrum_edge_resources_path=$sp_real/var-lib-ferrum/.bastion-id"
selinux_paths resources-is-missing-state-dir refuse -e "ferrum_edge_state_dir=$sp_real/new-state" -e "ferrum_edge_resources_path=$sp_real/new-state"
# Kept Bastion data at the configured Nexus directory counts on an Edge-only host too.
mkdir "$sp/kept-nexus" && printf '{}\n' >"$sp/kept-nexus/.bastion-kept.json"
sp_inv="$sp/inv-edge.ini" selinux_paths state-dir-in-kept-nexus-on-edge-host refuse -e "ferrum_nexus_data_dir=$sp_real/kept-nexus" -e "ferrum_edge_state_dir=$sp_real/kept-nexus/edge"
rm -f "$sp/kept-nexus/.bastion-kept.json" && printf 'x\n' >"$sp/kept-nexus/.bastion-id"
sp_inv="$sp/inv-edge.ini" selinux_paths state-dir-in-bound-nexus-on-edge-host refuse -e "ferrum_nexus_data_dir=$sp_real/kept-nexus" -e "ferrum_edge_state_dir=$sp_real/kept-nexus/edge"
# Edge's own identity file (the one recorded for Edge) is no Nexus evidence: a redeploy still passes.
printf '%s\n' 0123456789abcdef0123456789abcdef >"$sp/kept-nexus/.bastion-id"
printf '{"dataDirBindings": {"edge": {"id": "0123456789abcdef0123456789abcdef"}}}\n' >"$sp/bastion.json"
sp_inv="$sp/inv-edge.ini" selinux_paths edge-own-identity-at-nexus-path-on-edge-host pass -e "ferrum_nexus_data_dir=$sp_real/kept-nexus" -e "ferrum_edge_state_dir=$sp_real/kept-nexus"
rm -f "$sp/bastion.json"
# Nexus data the inventory no longer names: recorded in bastion.json or mounted by an installed unit.
printf '{"dataDirs": {"nexus": "%s/var-lib-ferrum/nexus"}}\n' "$sp_real" >"$sp/bastion.json"
selinux_paths recorded-nexus-in-state-dir refuse
printf '{"dataDirBindings": {"nexus": {"configured": "/x", "realpath": "%s"}}}\n' "$sp_real" >"$sp/bastion.json"
selinux_paths state-dir-in-recorded-nexus refuse
grep -qF "($sp/bastion.json)" "$work/selinux-paths-state-dir-in-recorded-nexus.log" || die "the refusal does not name the record"
printf '{"dataDirs": {"nexus": "%s/var-lib-ferrum-nexus"}}\n' "$sp_real" >"$sp/bastion.json"
selinux_paths recorded-nexus-beside pass
printf '{"dataDirs": ' >"$sp/bastion.json"
selinux_paths unreadable-record fail
rm -f "$sp/bastion.json"
printf '[Service]\nExecStart=/usr/bin/podman run \\\n  --volume %s/var-lib-ferrum:/app/data:Z \\\n  img\n' "$sp_real" >"$sp/ferrum-nexus.service"
selinux_paths nexus-unit-mounts-state-dir refuse
printf '[Service]\n# ExecStart=/usr/bin/podman run --volume /old:/app/data img\nExecStart=/usr/bin/podman run --volume %s/var-lib-ferrum:/app/data img\n' "$sp_real" >"$sp/ferrum-nexus.service"
selinux_paths nexus-unit-after-commented-volume refuse
printf '[Service]\nExecStart=/usr/bin/podman run --volume %s/var-lib-ferrum-nexus:/app/data img\n' "$sp_real" >"$sp/ferrum-nexus.service"
selinux_paths nexus-unit-beside pass
rm -f "$sp/ferrum-nexus.service"
# Bind mounts, compared through the fixture mount table (device and path inside the filesystem).
mkdir "$sp/mnt-edge" "$sp/var-lib-ferrum-nexus"
sp_root='22 1 253:0 / / rw,relatime shared:1 - xfs /dev/vda3 rw'
printf '%s\n40 22 253:0 %s/var-lib-ferrum-nexus/sub %s/mnt-edge rw shared:4 - xfs /dev/vda3 rw\n' "$sp_root" "$sp_real" "$sp_real" >"$sp/mountinfo"
selinux_paths nexus-subdir-bound-at-state-dir refuse -e "ferrum_edge_state_dir=$sp_real/mnt-edge" -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum-nexus"
printf '%s\n40 22 253:0 %s/shared %s/mnt-edge rw shared:4 - xfs /dev/vda3 rw\n' "$sp_root" "$sp_real" "$sp_real" >"$sp/mountinfo"
selinux_paths other-dir-bound-at-state-dir pass -e "ferrum_edge_state_dir=$sp_real/mnt-edge" -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum-nexus"
printf '%s\n40 22 253:0 %s/var-lib-ferrum/sub %s/var-lib-ferrum-nexus/edge rw shared:4 - xfs /dev/vda3 rw\n' "$sp_root" "$sp_real" "$sp_real" >"$sp/mountinfo"
selinux_paths state-subdir-bound-inside-nexus refuse -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum-nexus"
printf '%s\n40 22 253:0 %s/shared %s/var-lib-ferrum-nexus/other rw shared:4 - xfs /dev/vda3 rw\n' "$sp_root" "$sp_real" "$sp_real" >"$sp/mountinfo"
selinux_paths other-dir-bound-inside-nexus pass -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum-nexus"
printf '%s\n40 22 253:0 %s/etc-ferrum %s/var-lib-ferrum-nexus/config rw shared:4 - xfs /dev/vda3 rw\n' "$sp_root" "$sp_real" "$sp_real" >"$sp/mountinfo"
selinux_paths resources-dir-bound-inside-nexus refuse -e "ferrum_nexus_data_dir=$sp_real/var-lib-ferrum-nexus"
grep -qF 'holding the resources document' "$work/selinux-paths-resources-dir-bound-inside-nexus.log" || die "the refusal does not name the resources document"
# An overmount: a bind over the state directory's parent hides the volume listed at the state
# directory, so the state directory is what the bind shows (here, inside the Nexus data directory).
overmount() { # overmount <bind root>
  printf '%s\n50 22 253:16 / %s/var-lib-ferrum rw shared:5 - xfs /dev/vdb rw\n51 22 253:0 %s %s rw shared:6 - xfs /dev/vda3 rw\n' \
    "$sp_root" "$sp_real" "$1" "$sp_real" >"$sp/mountinfo"
}
overmount /bastion-fixture-nexus
selinux_paths state-dir-under-overmount-of-nexus refuse -e ferrum_nexus_data_dir=/bastion-fixture-nexus
grep -qF 'overlapping: /bastion-fixture-nexus (ferrum_nexus_data_dir)' "$work/selinux-paths-state-dir-under-overmount-of-nexus.log" || die "the overmount refusal does not name the Nexus directory"
overmount /bastion-fixture-other
selinux_paths state-dir-under-other-overmount pass -e ferrum_nexus_data_dir=/bastion-fixture-nexus
printf '%s\n' "$sp_root" >"$sp/mountinfo"
rm -rf -- "$sp"
record "ferrum_edge before SELinux relabeling: refuses a symlinked state directory, the root, one whose name needs escaping or ends in a newline, a mount nested in it, an overlap with a Nexus data directory configured on a Nexus host, recorded in bastion.json or mounted by ferrum-nexus.service (by path, symlinked parent, bind of either into or onto the other, overmount), a resources path that is a directory (trailing slash, directory, symlink to one) or lies in a Nexus data directory (directly, bound into one, or a symlink where it stands or to a file there), and an identity file name that is not a plain name, a resources path at the state directory or its identity file or resolving to a name that needs escaping, and kept or bound Bastion data at the configured Nexus directory on an Edge-only host; the Nexus unit's commented lines are ignored; an unreadable record stops the check; a fresh host, an existing document, a volume at the state directory, sibling Nexus directories, Nexus configured for other hosts (also where Edge's own recorded identity is), other binds and overmounts, a custom identity file name and non-file modes pass (47 scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# Zero-host inventory guard: site.yml, verify.yml and remove.yml must fail when an external
# inventory defines no hosts in any Ferrum group (instead of exiting 0 with no hosts matched).
t0=$(now)
cat >"$work/empty-inv.yml" <<'YAML'
all:
  children:
    unrelated:
      hosts:
        other-1:
          ansible_host: 192.0.2.10
YAML
for pb in site.yml verify.yml remove.yml; do
  rc=0
  log="$work/empty-inv-${pb%.yml}.log"
  ANSIBLE_CONFIG="$bundle/ansible.cfg" ansible-playbook -i "$work/empty-inv.yml" \
    "$bundle/playbooks/$pb" >"$log" 2>&1 || rc=$?
  if ! { [[ $rc -ne 0 ]] && grep -q 'The inventory defines no hosts in any Ferrum group' "$log"; }; then
    tail -30 "$log" >&2
    die "empty inventory: expected $pb to fail with zero-host guard (exit $rc)"
  fi
done
record "zero-host inventory guard: site.yml, verify.yml and remove.yml refuse an inventory with no Ferrum hosts (controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# Limited required-product-group guard: when the CLI passes `--limit <hosts>` (which drops Play 1's
# implicit `localhost`), Play 2's pre_tasks must still refuse a missing `bastion_required_groups`
# entry before `ferrum_host` or any product role runs.
t0=$(now)
cat >"$work/missing-group-inv.yml" <<'YAML'
all:
  children:
    ferrum_edge:
      hosts:
        gw-1:
          ansible_connection: local
          ansible_become: false
YAML
rc=0
log="$work/missing-required-group.log"
ANSIBLE_CONFIG="$bundle/ansible.cfg" ansible-playbook -i "$work/missing-group-inv.yml" \
  --limit gw-1 \
  -e '{"bastion_allowed_hosts": ["gw-1"], "bastion_required_groups": ["ferrum_foundry"]}' \
  "$bundle/playbooks/site.yml" >"$log" 2>&1 || rc=$?
if ! { [[ $rc -ne 0 ]] \
  && grep -q "Required Ferrum product group 'ferrum_foundry' has no allowed hosts" "$log" \
  && ! grep -q 'ferrum_host :' "$log"; }; then
  tail -30 "$log" >&2
  die "limited required-group guard: expected site.yml --limit gw-1 to fail before ferrum_host (exit $rc)"
fi
record "limited required-group guard: site.yml with --limit refuses missing bastion_required_groups before ferrum_host (controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# ferrum_nexus's data-directory mount on SELinux hosts, on the controller: a private label (`Z`)
# only when the host reports SELinux enabled; other hosts keep the unlabeled mount and an
# unchanged unit.
t0=$(now)
ANSIBLE_ROLES_PATH="$bundle/roles" ansible-playbook -i localhost, "$here/nexus-selinux-mounts.yml" \
  -e "{\"unit_out\": \"$work/nexus-selinux-unit.service\"}" \
  >"$work/nexus-selinux-mounts.log" 2>&1 || { tail -30 "$work/nexus-selinux-mounts.log" >&2; die "nexus-selinux-mounts"; }
grep -q 'nexus-selinux-mounts: ok (9 scenarios)' "$work/nexus-selinux-mounts.log" || die "nexus-selinux-mounts: scenarios did not all run"
# The rendered unit's own start-time check (ExecStartPre awk, systemd's $$ unescaped), run against
# fixture mount tables in place of /proc/self/mountinfo.
nexus_awk_line=$(grep '^ExecStartPre=/usr/bin/awk ' "$work/nexus-selinux-unit.service") || die "nexus-selinux-mounts: no start-time mount check"
nexus_awk_cmd=${nexus_awk_line#ExecStartPre=}
nexus_awk_cmd=${nexus_awk_cmd//\$\$/\$}
nexus_awk_cmd=${nexus_awk_cmd% /proc/self/mountinfo}
nexus_start_check() { # nexus_start_check <name> <0|1> <mountinfo lines...>
  local name=$1 expect=$2 rc=0
  shift 2
  printf '%s\n' "$@" >"$work/nexus-mountinfo-$name"
  eval "$nexus_awk_cmd \"\$work/nexus-mountinfo-\$name\"" >/dev/null 2>"$work/nexus-start-check-$name.log" || rc=$?
  [[ $rc -eq $expect ]] || die "nexus start-time mount check $name: expected exit $expect, got $rc"
}
nexus_root_line='22 1 253:0 / / rw,relatime shared:1 - xfs /dev/vda3 rw'
nexus_start_check plain 0 "$nexus_root_line"
nexus_start_check volume-at-data-dir 0 "$nexus_root_line" '30 22 253:0 / /var/lib/ferrum-nexus rw shared:2 - xfs /dev/vdb rw'
nexus_start_check prefix-sibling 0 "$nexus_root_line" '30 22 253:0 / /var/lib/ferrum-nexus-backup rw shared:2 - xfs /dev/vdb rw'
nexus_start_check nested 1 "$nexus_root_line" '31 22 253:0 /srv /var/lib/ferrum-nexus/shared rw shared:3 - xfs /dev/vdc rw'
nexus_start_check nested-escaped 1 "$nexus_root_line" '31 22 253:0 /srv /var/lib/ferrum-nexus/shared\040data rw shared:3 - xfs /dev/vdc rw'
grep -qF '/var/lib/ferrum-nexus/shared is mounted inside it' "$work/nexus-start-check-nested.log" || die "nexus start-time mount check does not name the nested mount"
# The rendered start-time identity check (ExecStartPre /bin/sh, systemd's $$ and %% unescaped), run
# with fixture paths, identity hash and file name in place of the rendered ones (sha256sum from
# PATH: /usr/bin/sha256sum is GNU coreutils' path on the target).
nexus_sh_line=$(grep '^ExecStartPre=/bin/sh ' "$work/nexus-selinux-unit.service") || die "nexus-selinux-mounts: no start-time identity check"
nexus_sh_cmd=${nexus_sh_line#ExecStartPre=}
nexus_sh_cmd=${nexus_sh_cmd//\$\$/\$}
nexus_pct='%%'
nexus_sh_cmd=${nexus_sh_cmd//"$nexus_pct"/%}
nexus_sh_cmd=${nexus_sh_cmd% /var/lib/ferrum-nexus /var/lib/ferrum-nexus *}
[[ $nexus_sh_cmd == *"' ferrum-nexus" ]] || die "nexus-selinux-mounts: unexpected start-time identity check: $nexus_sh_line"
nexus_sha256=$(command -v sha256sum || command -v /sbin/sha256sum) || die "nexus-selinux-mounts: sha256sum not found"
nexus_sh_cmd=${nexus_sh_cmd//\/usr\/bin\/sha256sum/$nexus_sha256}
nr=$(mktemp -d "${TMPDIR:-/tmp}/bastion-nexus-start.XXXXXX")
nr_real=$(cd "$nr" && pwd -P)
mkdir "$nr/a" "$nr/b" "$nr/empty" && ln -s "$nr_real/a" "$nr/link"
nexus_id_a=0123456789abcdef0123456789abcdef
printf '%s\n' "$nexus_id_a" >"$nr/a/.bastion-id"
printf '%s\n' fedcba9876543210fedcba9876543210 >"$nr/b/.bastion-id"
nexus_hash_a=$(printf '%s' "$nexus_id_a" | "$nexus_sha256") && nexus_hash_a=${nexus_hash_a%% *}
nexus_resolve_check() { # nexus_resolve_check <name> <0|1> <configured> <resolved> [hash] [id file]
  local name=$1 expect=$2 rc=0
  set -- "$3" "$4" "${5:-$nexus_hash_a}" "${6:-.bastion-id}"
  eval "$nexus_sh_cmd \"\$1\" \"\$2\" \"\$3\" \"\$4\"" >/dev/null 2>"$work/nexus-resolve-check-$name.log" || rc=$?
  [[ $rc -eq $expect ]] || die "nexus start-time identity check $name: expected exit $expect, got $rc"
}
nexus_resolve_check unchanged 0 "$nr_real/a" "$nr_real/a"
nexus_resolve_check symlinked-parent-unchanged 0 "$nr_real/link" "$nr_real/a"
nexus_resolve_check other-identity 1 "$nr_real/b" "$nr_real/b"
grep -qF "$nr_real/b: its .bastion-id is not the one recorded" "$work/nexus-resolve-check-other-identity.log" || die "nexus start-time identity check does not name the directory"
nexus_resolve_check no-identity 1 "$nr_real/empty" "$nr_real/empty"
# Whitespace around the token is ignored (as ferrum_host reads it); anything else is refused.
printf '  %s \n\n' "$nexus_id_a" >"$nr/empty/.bastion-id"
nexus_resolve_check identity-with-whitespace 0 "$nr_real/empty" "$nr_real/empty"
printf '%sx\n' "$nexus_id_a" >"$nr/empty/.bastion-id"
nexus_resolve_check identity-with-trailing-garbage 1 "$nr_real/empty" "$nr_real/empty"
printf '%s\n' "$nexus_id_a" >"$nr/empty/.custom-id"
nexus_resolve_check custom-identity-file 0 "$nr_real/empty" "$nr_real/empty" "$nexus_hash_a" .custom-id
rm -f "$nr/empty/.bastion-id"
ln -s "$nr_real/a/.bastion-id" "$nr/empty/.bastion-id"
nexus_resolve_check symlinked-identity 1 "$nr_real/empty" "$nr_real/empty"
ln -sfn "$nr_real/b" "$nr/link"
nexus_resolve_check symlinked-parent-redirected 1 "$nr_real/link" "$nr_real/a"
grep -qF "resolves to $nr_real/b, not $nr_real/a" "$work/nexus-resolve-check-symlinked-parent-redirected.log" || die "nexus start-time identity check does not name the new target"
rm -rf -- "$nr"
record "ferrum_nexus data mount: private SELinux label on the data directory when SELinux is enabled (enforcing, permissive), with start-time checks that the data directory still resolves to the checked path and holds the recorded identity (unchanged, symlinked parent, other, missing, whitespace-padded, trailing-garbage, custom-named and symlinked identity file, redirected parent executed) and has no nested mounts (normalized data path; plain, volume, prefix-sibling, nested and escaped mount tables executed); the labeled unit is the unlabeled one plus those lines; unlabeled and without SELinux lines when disabled, without the selinux library or without the fact; the identity file follows ferrum_host_dir_id_file; ferrum_host's provenance task still reads the data directory from the labeled unit (9 render scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# ferrum_nexus's check before that relabeling (tasks/selinux_paths.yml), on the controller against
# fixture paths and a fixture mount table: the data directory must be a real directory with a plain
# name, without nested mounts and apart from the Edge state directory. The fixtures live under
# TMPDIR because the checkout's own path may contain characters the check refuses.
t0=$(now)
np=$(mktemp -d "${TMPDIR:-/tmp}/bastion-nexus-selinux-paths.XXXXXX")
np_real=$(cd "$np" && pwd -P)
nexus_selinux_paths() { # nexus_selinux_paths <name> <pass|refuse> [ansible-playbook args...]
  local name=$1 expect=$2 rc=0 log="$work/nexus-selinux-paths-$1.log"
  shift 2
  ANSIBLE_ROLES_PATH="$bundle/roles" ansible-playbook -i localhost, "$here/nexus-selinux-paths.yml" \
    -e "ferrum_nexus_data_dir=$np_real/var-lib-ferrum-nexus" -e "ferrum_edge_state_dir=$np_real/var-lib-ferrum" \
    -e "ferrum_nexus_mountinfo_path=$np/mountinfo" -e "ferrum_nexus_host_record_path=$np/bastion.json" \
    -e "ferrum_nexus_edge_unit_path=$np/ferrum-edge.service" "$@" >"$log" 2>&1 || rc=$?
  case "$expect" in
    pass) [[ $rc -eq 0 ]] && grep -q 'nexus-selinux-paths: pass' "$log" ;;
    refuse) [[ $rc -ne 0 ]] && grep -q 'Refusing: the data directory must be a real directory' "$log" ;;
  esac || { tail -30 "$log" >&2; die "nexus-selinux-paths $name: expected $expect (exit $rc)"; }
}
mkdir -p "$np/var-lib-ferrum" "$np/shared" "$np/data dir"
printf '22 1 253:0 / / rw,relatime shared:1 - xfs /dev/vda3 rw\n' >"$np/mountinfo"
nexus_selinux_paths fresh pass
mkdir "$np/var-lib-ferrum-nexus"
nexus_selinux_paths existing-dir pass
printf '30 22 253:16 / %s/var-lib-ferrum-nexus rw,relatime shared:2 - xfs /dev/vdb rw\n' "$np_real" >>"$np/mountinfo"
nexus_selinux_paths data-dir-is-a-mount pass # a dedicated volume at the data directory itself
printf '31 30 253:32 /srv %s/var-lib-ferrum-nexus/shared\\040data rw,relatime shared:3 - xfs /dev/vdc rw\n' "$np_real" >>"$np/mountinfo"
nexus_selinux_paths nested-mount refuse
grep -qF "$np_real/var-lib-ferrum-nexus/shared" "$work/nexus-selinux-paths-nested-mount.log" || die "the Nexus refusal does not name the nested mount"
head -2 "$np/mountinfo" >"$np/mountinfo.tmp" && mv "$np/mountinfo.tmp" "$np/mountinfo"
ln -s "$np/shared" "$np/data-link"
nexus_selinux_paths data-dir-symlink refuse -e "ferrum_nexus_data_dir=$np_real/data-link"
nexus_selinux_paths data-dir-with-space refuse -e "{\"ferrum_nexus_data_dir\": \"$np_real/data dir\"}"
nexus_selinux_paths data-dir-in-edge-state-dir refuse -e "ferrum_nexus_data_dir=$np_real/var-lib-ferrum/nexus"
nexus_selinux_paths edge-state-dir-in-data-dir refuse -e "ferrum_edge_state_dir=$np_real/var-lib-ferrum-nexus/edge"
nexus_selinux_paths same-dir-as-edge refuse -e "ferrum_edge_state_dir=$np_real/var-lib-ferrum-nexus/"
ln -s "$np/var-lib-ferrum" "$np/edge-link"
nexus_selinux_paths edge-overlap-via-symlinked-parent refuse -e "ferrum_nexus_data_dir=$np_real/edge-link/nexus"
nexus_selinux_paths edge-state-dir-symlink-into-data-dir refuse -e "ferrum_edge_state_dir=$np_real/data-link" -e "ferrum_nexus_data_dir=$np_real/shared"
nexus_selinux_paths prefix-sibling-of-edge pass -e "ferrum_edge_state_dir=$np_real/var-lib-ferrum-nexu"
# Edge state the inventory no longer names: recorded in bastion.json or used by an installed unit.
printf '{"dataDirs": {"edge": "%s/var-lib-ferrum-nexus/edge"}}\n' "$np_real" >"$np/bastion.json"
nexus_selinux_paths recorded-edge-in-data-dir refuse
printf '{"dataDirBindings": {"edge": {"configured": "/x", "realpath": "%s"}}}\n' "$np_real" >"$np/bastion.json"
nexus_selinux_paths data-dir-in-recorded-edge refuse
grep -qF "($np/bastion.json)" "$work/nexus-selinux-paths-data-dir-in-recorded-edge.log" || die "the Nexus refusal does not name the record"
printf '{"dataDirs": {"edge": "%s/var-lib-ferrum"}}\n' "$np_real" >"$np/bastion.json"
nexus_selinux_paths recorded-edge-beside pass
rm -f "$np/bastion.json"
printf '[Service]\nWorkingDirectory=%s/var-lib-ferrum-nexus/edge\n' "$np_real" >"$np/ferrum-edge.service"
nexus_selinux_paths edge-unit-workdir-in-data-dir refuse
printf '[Service]\nExecStart=/usr/bin/podman run --workdir %s/var-lib-ferrum-nexus img\n' "$np_real" >"$np/ferrum-edge.service"
nexus_selinux_paths edge-container-unit-workdir-is-data-dir refuse
rm -f "$np/ferrum-edge.service"
# Bind mounts, compared through the fixture mount table (device and path inside the filesystem).
mkdir "$np/mnt-nexus" "$np/alias"
nexus_root='22 1 253:0 / / rw,relatime shared:1 - xfs /dev/vda3 rw'
printf '%s\n40 22 253:0 %s/var-lib-ferrum/sub %s/mnt-nexus rw shared:4 - xfs /dev/vda3 rw\n' "$nexus_root" "$np_real" "$np_real" >"$np/mountinfo"
nexus_selinux_paths edge-subdir-bound-at-data-dir refuse -e "ferrum_nexus_data_dir=$np_real/mnt-nexus"
printf '%s\n40 22 253:0 %s/shared %s/mnt-nexus rw shared:4 - xfs /dev/vda3 rw\n' "$nexus_root" "$np_real" "$np_real" >"$np/mountinfo"
nexus_selinux_paths other-dir-bound-at-data-dir pass -e "ferrum_nexus_data_dir=$np_real/mnt-nexus"
printf '%s\n41 22 253:0 %s/var-lib-ferrum-nexus %s/alias rw shared:5 - xfs /dev/vda3 rw\n' "$nexus_root" "$np_real" "$np_real" >"$np/mountinfo"
nexus_selinux_paths edge-in-bind-alias-of-data-dir refuse -e "ferrum_edge_state_dir=$np_real/alias/edge"
# A volume at ovr/nexus hidden by a bind of an Edge subdirectory over ovr: the visible mount counts.
printf '%s\n30 22 253:16 / %s/ovr/nexus rw shared:6 - xfs /dev/vdb rw\n31 22 253:0 %s/var-lib-ferrum/sub %s/ovr rw shared:7 - xfs /dev/vda3 rw\n' \
  "$nexus_root" "$np_real" "$np_real" "$np_real" >"$np/mountinfo"
nexus_selinux_paths data-dir-under-overmounted-edge-bind refuse -e "ferrum_nexus_data_dir=$np_real/ovr/nexus"
printf '%s\n30 22 253:16 / %s/ovr/nexus rw shared:6 - xfs /dev/vdb rw\n' "$nexus_root" "$np_real" >"$np/mountinfo"
nexus_selinux_paths data-dir-on-own-volume-beside-edge pass -e "ferrum_nexus_data_dir=$np_real/ovr/nexus"
# A bind mount inside the Edge directory of part of the data directory, and of something else.
printf '%s\n32 22 253:0 %s/var-lib-ferrum-nexus/logs %s/var-lib-ferrum/logs rw shared:8 - xfs /dev/vda3 rw\n' \
  "$nexus_root" "$np_real" "$np_real" >"$np/mountinfo"
nexus_selinux_paths data-subdir-bound-inside-edge refuse
printf '%s\n32 22 253:0 %s/shared %s/var-lib-ferrum/logs rw shared:8 - xfs /dev/vda3 rw\n' \
  "$nexus_root" "$np_real" "$np_real" >"$np/mountinfo"
nexus_selinux_paths other-dir-bound-inside-edge pass
printf '%s\n' "$nexus_root" >"$np/mountinfo"
# The identity file name goes into the unit's start check: refused before ferrum_host writes it.
nexus_selinux_paths id-file-with-space refuse -e '{"ferrum_host_dir_id_file": "bastion id"}'
nexus_selinux_paths id-file-dot-dot refuse -e ferrum_host_dir_id_file=..
nexus_selinux_paths id-file-custom pass -e ferrum_host_dir_id_file=.custom-id
# A trailing newline would split the unit's command lines.
nexus_selinux_paths data-dir-trailing-newline refuse -e "{\"ferrum_nexus_data_dir\": \"$np_real/var-lib-ferrum-nexus\\n\"}"
rm -rf -- "$np"
record "ferrum_nexus before SELinux relabeling: refuses a symlinked data directory, one whose name needs escaping or ends in a newline, a mount nested in it, an identity file name that is not a plain name, and an overlap with an Edge state directory (either way, the same directory, through a symlinked parent or a symlinked Edge directory, through a bind mount of an Edge subdirectory, also one that hides a volume, or of the data directory, a bind of part of the data directory inside Edge, recorded in bastion.json or used by an installed Edge unit); a fresh host, an existing directory, a volume mounted at the data directory, an unrelated directory bound there or inside Edge, a prefix-sibling Edge directory, a recorded Edge directory beside it and a custom identity file name pass (29 scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

# ferrum_edge's settings files per mode, rendered on the controller: a data plane never gets the
# database URL or a control-plane admin key (value, native reference or container --env) and gets an
# admin key of its own; a control plane gets the database URL and its own admin key.
t0=$(now)
sbm="$work/secrets-by-mode"
# render_mode <name> <mode> [scenario_refs JSON]
render_mode() {
  local name=$1 mode=$2 refs=${3:-'{}'} log="$work/secrets-by-mode-$1.log"
  mkdir -p "$sbm/$name"
  BASTION_SECRET_EDGE_ADMIN_JWT=sbm-admin BASTION_SECRET_EDGE_CP_DP_JWT=sbm-cpdp \
    BASTION_SECRET_EDGE_DB_URL=sbm-db-url BASTION_SECRET_EDGE_METRICS_BEARER=sbm-metrics \
    BASTION_SECRET_EDGE_DP_ADMIN_JWT=sbm-dp-own \
    ansible-playbook -i localhost, "$here/secrets-by-mode.yml" \
    -e "{\"bundle\": \"$bundle\", \"out_dir\": \"$sbm/$name\", \"scenario_mode\": \"$mode\", \"scenario_refs\": $refs}" \
    >"$log" 2>&1 || { tail -30 "$log" >&2; die "secrets-by-mode $name: render failed"; }
}
render_mode dp dp
render_mode dp-ref dp '{"FERRUM_DB_URL": {"vault": "secret/ferrum/db#url"}, "FERRUM_ADMIN_JWT_SECRET": {"vault": "secret/ferrum/cp#admin"}}'
render_mode cp cp
render_mode cp-ref cp '{"FERRUM_DB_URL": {"vault": "secret/ferrum/db#url"}}'
for name in dp dp-ref; do
  ! grep -q 'FERRUM_DB_URL\|sbm-db-url' "$sbm/$name"/* || die "secrets-by-mode $name: a data plane got the database URL"
  grep -q '^FERRUM_CP_DP_GRPC_JWT_SECRET="sbm-cpdp"$' "$sbm/$name/ferrum-edge.secrets.env" \
    || die "secrets-by-mode $name: the data plane lost its gRPC JWT secret"
  ! grep -q 'sbm-admin\|secret/ferrum/cp#admin' "$sbm/$name"/* \
    || die "secrets-by-mode $name: a data plane got the control plane's admin key"
  grep -q '^FERRUM_ADMIN_JWT_SECRET="sbm-dp-own"$' "$sbm/$name/ferrum-edge.secrets.env" \
    || die "secrets-by-mode $name: the data plane has no admin key of its own"
done
grep -q '^FERRUM_DB_URL="sbm-db-url"$' "$sbm/cp/ferrum-edge.secrets.env" || die "secrets-by-mode cp: no database URL"
grep -q '^FERRUM_ADMIN_JWT_SECRET="sbm-admin"$' "$sbm/cp/ferrum-edge.secrets.env" || die "secrets-by-mode cp: no admin key"
! grep -q 'sbm-dp-own' "$sbm/cp"/* || die "secrets-by-mode cp: the control plane got the data planes' admin key"
grep -q '^FERRUM_DB_URL_VAULT="secret/ferrum/db#url"$' "$sbm/cp-ref/ferrum-edge.env" \
  || die "secrets-by-mode cp-ref: no database URL reference"
! grep -q 'sbm-db-url' "$sbm/cp-ref/ferrum-edge.secrets.env" || die "secrets-by-mode cp-ref: value written beside its reference"
record "ferrum_edge secrets by mode: dp gets no database URL and an admin key of its own, cp gets the database URL and its admin key (controller)" pass "$(elapsed "$t0" "$(now)")"

# ferrum_edge's service account IDs (issue #31), on the controller: a fixture `getent` answers from
# fixture group and passwd files. An existing account keeps its IDs (the edge-cloud-init module's
# installer allocates system IDs); the container method, which runs as ferrum_edge_uid:gid, refuses
# an existing account with other IDs before any change.
t0=$(now)
ai="$work/account-ids"
rm -rf -- "$ai" && mkdir -p "$ai/bin"
cat >"$ai/bin/getent" <<'SH'
#!/bin/sh
# getent <database> <key>, answered from $BASTION_IT_GETENT_DIR/<database> (exit 2: not found).
[ -f "$BASTION_IT_GETENT_DIR/$1" ] || exit 2
awk -F: -v k="$2" '$1 == k { print; found = 1 } END { exit found ? 0 : 2 }' "$BASTION_IT_GETENT_DIR/$1"
SH
chmod 0755 "$ai/bin/getent"
account_ids() { # account_ids <name> <uid:gid|refuse> [ansible-playbook args...]
  local name=$1 expect=$2 rc=0 log="$work/account-ids-$1.log"
  shift 2
  PATH="$ai/bin:$PATH" BASTION_IT_GETENT_DIR="$ai/db" ANSIBLE_ROLES_PATH="$bundle/roles" \
    ansible-playbook -i localhost, "$here/account-ids.yml" "$@" >"$log" 2>&1 || rc=$?
  case "$expect" in
    refuse) [[ $rc -ne 0 ]] && grep -q 'Bastion does not renumber an existing service account' "$log" ;;
    *) [[ $rc -eq 0 ]] && grep -q "account-ids: $expect\"" "$log" ;;
  esac || { tail -30 "$log" >&2; die "account-ids $name: expected $expect (exit $rc)"; }
}
mkdir -p "$ai/db"
account_ids new-host 65532:65532
account_ids new-host-container 65532:65532 -e ferrum_edge_install_method=container
printf 'ferrum:x:988:\n' >"$ai/db/group"
printf 'ferrum:x:999:988::/var/lib/ferrum:/usr/sbin/nologin\n' >"$ai/db/passwd"
account_ids cloud-init-account 999:988
account_ids cloud-init-account-uid-set 999:988 -e ferrum_edge_uid=65532 -e ferrum_edge_gid=65532
account_ids cloud-init-account-container refuse -e ferrum_edge_install_method=container
account_ids cloud-init-account-container-ids-set 999:988 -e ferrum_edge_install_method=container \
  -e ferrum_edge_uid=999 -e ferrum_edge_gid=988
printf 'ferrum:x:999:987::/var/lib/ferrum:/usr/sbin/nologin\n' >"$ai/db/passwd"
account_ids other-primary-group refuse
grep -q 'has primary GID 987' "$work/account-ids-other-primary-group.log" || die "the refusal does not name the primary GID"
: >"$ai/db/passwd"
account_ids group-only 65532:988
printf 'ferrum:x:65532:\n' >"$ai/db/group"
printf 'ferrum:x:65532:65532::/var/lib/ferrum:/usr/sbin/nologin\n' >"$ai/db/passwd"
account_ids role-account-container 65532:65532 -e ferrum_edge_install_method=container
rm -rf -- "$ai"
record "ferrum_edge service account IDs: a new account gets ferrum_edge_uid/gid, an existing one (also only its group) keeps its IDs even when they are set, and one whose primary group is another group is refused; the container method refuses an existing account with other IDs before any change and accepts IDs set to match (9 scenarios on the controller)" \
  pass "$(elapsed "$t0" "$(now)")"

if [[ $static_only -eq 1 ]]; then
  status="PASS (static only)"
  exit 0
fi

# --- Foundry image as the role's account ------------------------------------------------------
# The ferrum_foundry unit runs the pinned image with the role's own UID and GID instead of the
# image's. Start that image with the role's identity and container restrictions (no gateway behind
# it) and wait for the image's own health check (GET /api/health/live).
t0=$(now)
foundry_defaults="$bundle/roles/ferrum_foundry/defaults/main.yml"
foundry_default() { python3 -I -c 'import sys, yaml; print(yaml.safe_load(open(sys.argv[1], encoding="utf-8"))[sys.argv[2]])' "$foundry_defaults" "$1"; }
foundry_image=$(foundry_default ferrum_foundry_image)
foundry_user="$(foundry_default ferrum_foundry_uid):$(foundry_default ferrum_foundry_gid_runtime)"
FERRUM_JWT_SECRET=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
FERRUM_TRUSTED_PROXY_SECRET=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
export FERRUM_JWT_SECRET FERRUM_TRUSTED_PROXY_SECRET
docker run --detach --name "$foundry_container" --network bridge --health-interval 2s \
  --read-only --tmpfs /tmp:rw,mode=1777 --cap-drop ALL --security-opt no-new-privileges --user "$foundry_user" \
  --env FERRUM_ADMIN_URL=http://127.0.0.1:9000 --env FERRUM_AUTH_MODE=trusted-proxy \
  --env FERRUM_JWT_SECRET --env FERRUM_TRUSTED_PROXY_SECRET "$foundry_image" >/dev/null
unset FERRUM_JWT_SECRET FERRUM_TRUSTED_PROXY_SECRET
health=starting
for _ in $(seq 1 60); do
  health=$(docker inspect --format '{{.State.Status}} {{.State.Health.Status}}' "$foundry_container")
  [[ "$health" == "running starting" ]] || break
  sleep 1
done
if [[ "$health" != "running healthy" ]]; then
  docker logs --tail 40 "$foundry_container" >&2
  die "Foundry did not become healthy as $foundry_user ($health)"
fi
[[ "$(docker exec "$foundry_container" /nodejs/bin/node -p 'process.getuid() + ":" + process.getgid()')" == "$foundry_user" ]] \
  || die "Foundry does not run as $foundry_user"
docker rm -f "$foundry_container" >/dev/null
record "ferrum_foundry image runs as the role's own account ($foundry_user, read-only, no capabilities): healthy" \
  pass "$(elapsed "$t0" "$(now)")"

# --- converge target ------------------------------------------------------------------------
t0=$(now)
if ! docker image inspect "$image" >/dev/null 2>&1; then
  image_built=1
fi
docker build --quiet --tag "$image" --file "$here/Dockerfile.ubuntu2404-systemd" "$here" >"$work/build.log" 2>&1 \
  || { cat "$work/build.log" >&2; die "docker build"; }
docker run --detach --name "$container" --hostname it-edge --privileged --cgroupns=private \
  --tmpfs /run --tmpfs /run/lock --label com.ferrumedge.bastion.test=ansible-it "$image" >/dev/null
for _ in $(seq 1 60); do
  state=$(docker exec "$container" systemctl is-system-running 2>/dev/null || true)
  [[ "$state" == "running" || "$state" == "degraded" ]] && break
  sleep 1
done
[[ "$state" == "running" || "$state" == "degraded" ]] || die "systemd did not boot in $container ($state)"
record "systemd target container boot" "pass ($state)" "$(elapsed "$t0" "$(now)")"

mkdir -p "$work/group_vars/all"
cat >"$work/inventory.yml" <<EOF
all:
  children:
    ferrum_edge:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
      children:
        ferrum_cp:
        ferrum_dp:
    ferrum_foundry:
    ferrum_nexus:
EOF
cat >"$work/group_vars/all/bastion.yml" <<'EOF'
bastion_stack: it
bastion_environment: ansible
bastion_target: vm-it
ferrum_edge_mode: file
ferrum_edge_env:
  FERRUM_LOG_LEVEL: info
EOF
cat >"$work/resources.valid.yaml" <<'EOF'
version: "1"
resource_counts: {proxies: 1, consumers: 0, plugin_configs: 0, upstreams: 0}
proxies:
  - id: bastion-it
    listen_path: /bastion-it
    backend_scheme: http
    backend_host: 127.0.0.1
    backend_port: 9
    strip_listen_path: true
consumers: []
plugin_configs: []
upstreams: []
EOF
# Integrity seal declares two proxies but carries one: `ferrum-edge validate` must refuse it.
sed 's/proxies: 1,/proxies: 2,/' "$work/resources.valid.yaml" >"$work/resources.invalid.yaml"

# Secrets only through the controller environment; values are random and must never appear in logs.
BASTION_SECRET_EDGE_ADMIN_JWT=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
BASTION_SECRET_EDGE_METRICS_BEARER=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
export BASTION_SECRET_EDGE_ADMIN_JWT BASTION_SECRET_EDGE_METRICS_BEARER
secret_values=("$BASTION_SECRET_EDGE_ADMIN_JWT" "$BASTION_SECRET_EDGE_METRICS_BEARER")

# play <log name> <expect rc: 0|fail> <playbook> [args...]; sets play_changed and play_seconds.
play() {
  local name=$1 expect=$2 playbook=$3
  shift 3
  local start rc=0
  start=$(now)
  (cd "$bundle" && ansible-playbook -i "$work/inventory.yml" "playbooks/$playbook" "$@") >"$work/$name.log" 2>&1 || rc=$?
  play_seconds=$(elapsed "$start" "$(now)")
  capture "$work/$name.log" "$evidence/$name.log"
  for value in "${secret_values[@]}"; do
    if grep -qF -- "$value" "$work/$name.log"; then die "$name: a secret value appeared in Ansible output"; fi
  done
  if [[ "$expect" == "0" && $rc -ne 0 ]]; then tail -40 "$work/$name.log" >&2; die "$name exited $rc"; fi
  if [[ "$expect" == "fail" && $rc -eq 0 ]]; then die "$name succeeded but must fail"; fi
  play_changed=$(sed -nE 's/^it-edge[[:space:]]*:.*changed=([0-9]+).*/\1/p' "$work/$name.log" | tail -1)
  play_changed=${play_changed:-0}
}

in_target() { docker exec "$container" "$@"; }
http_code() {
  in_target python3 -c '
import sys, urllib.request, urllib.error
try:
    print(urllib.request.urlopen(sys.argv[1], timeout=5).status)
except urllib.error.HTTPError as e:
    print(e.code)
except Exception:
    print(0)
' "$1"
}

# 1. Binary Edge refuses custom ferrum_edge_state_dir before recording the host (Sol F4), then first converge.
play site-custom-state-refuse fail site.yml -e ferrum_edge_state_dir=/var/lib/custom-edge
grep -q 'unsupported for binary installs' "$work/site-custom-state-refuse.log" || die "binary Edge did not refuse custom ferrum_edge_state_dir"
in_target test ! -e /etc/ferrum/bastion.json || die "site.yml wrote bastion.json despite refusing custom binary ferrum_edge_state_dir"
record "site.yml refuses custom ferrum_edge_state_dir on binary Edge before recording host" pass "$play_seconds"

play site-1 0 site.yml
[[ "$(in_target systemctl is-active ferrum-edge.service)" == "active" ]] || die "ferrum-edge.service not active"
ready=$(in_target python3 -c 'import json, urllib.request; print(json.load(urllib.request.urlopen("http://127.0.0.1:9000/health")).get("ready"))')
[[ "$ready" == "True" ]] || die "/health not ready ($ready)"
arch=$(in_target uname -m)
want=$(suite_binary_sha256 "$repo" edge "ferrum-edge-linux-$arch")
got=$(in_target sha256sum /usr/local/bin/ferrum-edge | awk '{print $1}')
[[ -n "$want" && "$got" == "$want" ]] || die "installed binary sha256 $got != catalog $want"
in_target cat /etc/systemd/system/ferrum-edge.service | cmp -s - "$repo/vm/systemd/ferrum-edge.service" \
  || die "installed unit differs from vm/systemd/ferrum-edge.service"
[[ "$(in_target stat -c '%a %U %G' /etc/ferrum/ferrum-edge.secrets.env)" == "600 root root" ]] || die "secrets file mode/owner"
in_target setpriv --reuid ferrum --regid ferrum --init-groups cat /etc/ferrum/ferrum-edge.env >/dev/null \
  || die "the ferrum account cannot read its settings file"
! in_target setpriv --reuid ferrum --regid ferrum --init-groups cat /etc/ferrum/ferrum-edge.secrets.env >/dev/null 2>&1 \
  || die "the ferrum account can read the secret settings file"
[[ "$(in_target stat -c '%a %U %G' /etc/ferrum/ferrum-edge.env)" == "640 root ferrum" ]] || die "env file mode/owner"
in_target grep -q '^FERRUM_ADMIN_JWT_SECRET=' /etc/ferrum/ferrum-edge.secrets.env || die "admin JWT secret not written"
in_target python3 -c '
import json, re
r = json.load(open("/etc/ferrum/bastion.json"))
assert (r["stack"], r["environment"], r["target"], r["ownership"]) == ("it", "ansible", "vm-it", "managed"), r
assert r.get("dataDirs") == {"edge": "/var/lib/ferrum"}, r
b = r.get("dataDirBindings", {}).get("edge", {})
assert b.get("realpath") == "/var/lib/ferrum" and b.get("status") == "bound" and re.fullmatch(r"[0-9a-f]{32}", b.get("id", "")), b
assert "dev" not in b and "ino" not in b, b
assert open("/var/lib/ferrum/.bastion-id").read().strip() == b["id"]
' || die "/etc/ferrum/bastion.json"
[[ "$(http_code http://127.0.0.1:8000/bastion-it)" == "404" ]] || die "unexpected route before the resources change"
service_record=/etc/ferrum/.bastion-service-edge.json
[[ "$(in_target stat -c '%a %U %G %F' "$service_record")" == "600 root root regular file" ]] || die "the record of the running service: mode/owner"
for value in "${secret_values[@]}"; do
  ! in_target cat "$service_record" | grep -qF -- "$value" || die "a secret value appeared in $service_record"
done
record "site.yml first converge (unit active, /health ready, sha256 = catalog, unit = canonical, settings 0640 root:ferrum, secret settings 0600 root:root, service record 0600 root:root)" \
  "pass (changed=$play_changed)" "$play_seconds"

# 2. Idempotency.
play site-2 0 site.yml
[[ "$play_changed" == "0" ]] || die "second converge changed=$play_changed"
record "site.yml second converge" "pass (changed=0)" "$play_seconds"

# 2a. Secret settings files an earlier version wrote for the service group are closed by the next
# run, also those of a product this host no longer lists (its role does not run here). A link is
# left alone.
# shellcheck disable=SC2016 # $product expands in the target's shell
in_target sh -ec '
  chown root:ferrum /etc/ferrum/ferrum-edge.secrets.env
  chmod 0640 /etc/ferrum/ferrum-edge.secrets.env
  for product in foundry nexus; do
    printf "LEFTOVER=1\n" >"/etc/ferrum/ferrum-$product.secrets.env"
    chown root:ferrum "/etc/ferrum/ferrum-$product.secrets.env"
    chmod 0640 "/etc/ferrum/ferrum-$product.secrets.env"
  done'
play site-secrets-mode 0 site.yml
for product in edge foundry nexus; do
  [[ "$(in_target stat -c '%a %U %G' "/etc/ferrum/ferrum-$product.secrets.env")" == "600 root root" ]] \
    || die "site.yml did not correct ferrum-$product.secrets.env"
done
in_target sh -ec '
  rm -f /etc/ferrum/ferrum-foundry.secrets.env /etc/ferrum/ferrum-nexus.secrets.env
  printf "x\n" >/root/linked && chmod 0644 /root/linked
  ln -s /root/linked /etc/ferrum/ferrum-nexus.secrets.env'
play site-secrets-link 0 site.yml
[[ "$(in_target stat -c '%a' /root/linked)" == "644" ]] || die "site.yml changed the target of a linked secret settings file"
in_target rm -f /etc/ferrum/ferrum-nexus.secrets.env /root/linked
play site-secrets-settled 0 site.yml
[[ "$play_changed" == "0" ]] || die "site.yml changed=$play_changed after the secret settings files were corrected"
record "site.yml corrects secret settings files written group-readable, also for a product the host no longer lists" pass "$play_seconds"

# 2b. A host recorded for another stack is refused before any change; bastion_adopt_host takes it over.
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["stack"] = "other-stack"
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
play site-foreign fail site.yml
grep -q 'bastion_adopt_host=true' "$work/site-foreign.log" || die "foreign ownership record was not refused by ferrum_host"
[[ "$play_changed" == "0" ]] || die "site.yml changed=$play_changed on a host owned by another stack"
in_target python3 -c '
import json
assert json.load(open("/etc/ferrum/bastion.json"))["stack"] == "other-stack"
' || die "site.yml overwrote another stack's ownership record"
record "site.yml refuses a host recorded for another stack (record kept, changed=0)" pass "$play_seconds"
play remove-foreign fail remove.yml -e bastion_remove_confirm=ansible
grep -q 'PLAY \[Remove Ferrum' "$work/remove-foreign.log" && die "remove.yml went on to remove another stack's host"
in_target test -f /usr/local/bin/ferrum-edge || die "remove.yml removed files from another stack's host"
record "remove.yml refuses a host recorded for another stack" pass "$play_seconds"
play site-adopt 0 site.yml -e bastion_adopt_host=true
in_target python3 -c '
import json
r = json.load(open("/etc/ferrum/bastion.json"))
assert (r["stack"], r["environment"], r["target"], r["ownership"]) == ("it", "ansible", "vm-it", "managed"), r
' || die "bastion_adopt_host=true did not rewrite the ownership record"
record "site.yml -e bastion_adopt_host=true adopts the host (record rewritten)" "pass (changed=$play_changed)" "$play_seconds"

# 2c. A host recorded for the same stack/environment but a different target is also refused.
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["target"] = "vm-other"
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
play site-foreign-target fail site.yml
grep -q 'bastion_adopt_host=true' "$work/site-foreign-target.log" || die "foreign target ownership record was not refused by ferrum_host"
[[ "$play_changed" == "0" ]] || die "site.yml changed=$play_changed on a host owned by another target"
play remove-foreign-target fail remove.yml -e bastion_remove_confirm=ansible
grep -q 'PLAY \[Remove Ferrum' "$work/remove-foreign-target.log" && die "remove.yml went on to remove another target's host"
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["target"] = "vm-it"
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
record "site.yml and remove.yml refuse a host recorded for another target in the same stack/environment" pass "$play_seconds"

# 2d. Round-55 Opus F1/Sol F3 & Sol F6:
# - A pending binding in bastion.json meeting a directory with a foreign .bastion-id must be refused
#   BEFORE bastion.json is promoted to status=bound or product roles run.
# - An Era-2 {dev, ino} binding (without .bastion-id) migrates cleanly to .bastion-id on site.yml.
saved_rec=$(in_target cat /etc/ferrum/bastion.json)
saved_id=$(in_target cat /var/lib/ferrum/.bastion-id)
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {"configured": "/var/lib/ferrum", "realpath": "/var/lib/ferrum", "id": None, "status": "pending"}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
in_target sh -c 'echo deadbeefdeadbeefdeadbeefdeadbeef > /var/lib/ferrum/.bastion-id'
play site-pending-foreign-id fail site.yml
in_target python3 -c '
import json
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "pending" and b.get("id") is None, b
' || die "site.yml promoted a foreign .bastion-id from pending to bound!"
record "site.yml refuses foreign .bastion-id on pending binding without promoting to bound" pass "$play_seconds"

in_target rm -f /var/lib/ferrum/.bastion-id
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
st = os.stat("/var/lib/ferrum")
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {"configured": "/var/lib/ferrum", "realpath": "/var/lib/ferrum", "dev": st.st_dev, "ino": st.st_ino}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
play site-era2-migrate 0 site.yml
in_target python3 -c '
import json, re
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound" and re.fullmatch(r"[0-9a-f]{32}", b.get("id", "")), b
assert "dev" not in b and "ino" not in b, b
assert open("/var/lib/ferrum/.bastion-id").read().strip() == b["id"]
' || die "Era-2 {dev, ino} binding did not migrate cleanly to .bastion-id"
play site-era2-idem 0 site.yml
[[ "$play_changed" == "0" ]] || die "post-Era-2 migration site.yml changed=$play_changed"
record "site.yml migrates verified Era-2 {dev, ino} binding cleanly to .bastion-id (then changed=0)" pass "$play_seconds"

# Round-56 Opus F1/Sol F9: Era-3 path-only record (dataDirs only, no dataDirBindings, populated dir,
# canonical unit) must migrate cleanly on site.yml without being downgraded to pending!
in_target sh -c 'rm -f /var/lib/ferrum/.bastion-id && printf "era3-data\n" > /var/lib/ferrum/era3.db'
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["dataDirs"] = {"edge": "/var/lib/ferrum"}
r.pop("dataDirBindings", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
play site-era3-migrate 0 site.yml
in_target python3 -c '
import json, re
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound" and re.fullmatch(r"[0-9a-f]{32}", b.get("id", "")), b
assert open("/var/lib/ferrum/.bastion-id").read().strip() == b["id"]
assert open("/var/lib/ferrum/era3.db").read().strip() == "era3-data"
' || die "Era-3 path-only record did not migrate cleanly to .bastion-id"
play site-era3-idem 0 site.yml
[[ "$play_changed" == "0" ]] || die "post-Era-3 migration site.yml changed=$play_changed"
in_target rm -f /var/lib/ferrum/era3.db
record "site.yml migrates populated Era-3 path-only record cleanly to .bastion-id (then changed=0)" pass "$play_seconds"

# Round-56 Opus F2: an established Era-1 binding whose directory is (a) emptied (missing .bastion-id)
# or (b) absent must be refused by site.yml — including on repeated runs — without re-binding.
saved_era1_id=$(in_target cat /var/lib/ferrum/.bastion-id)
in_target mv /var/lib/ferrum /var/lib/ferrum-bak
in_target mkdir -p /var/lib/ferrum
play site-era1-empty-1 fail site.yml
play site-era1-empty-2 fail site.yml
in_target python3 -c '
import json, sys
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound" and b.get("id") == sys.argv[1], b
' "$saved_era1_id" || die "site.yml overwrote established binding on empty directory!"
in_target rmdir /var/lib/ferrum
play site-era1-absent-1 fail site.yml
play site-era1-absent-2 fail site.yml
in_target test ! -e /var/lib/ferrum || die "site.yml recreated absent directory on established binding!"
in_target python3 -c '
import json, sys
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound" and b.get("id") == sys.argv[1], b
' "$saved_era1_id" || die "site.yml overwrote established binding on absent directory!"
in_target mv /var/lib/ferrum-bak /var/lib/ferrum
record "site.yml refuses empty or absent directory for established binding across repeated runs" pass "$play_seconds"
: "$saved_rec" "$saved_id"

# 3. Verify and drift (no changes).
play verify-1 0 verify.yml
[[ "$play_changed" == "0" ]] || die "verify.yml changed=$play_changed"
record "verify.yml" "pass (changed=0)" "$play_seconds"
play drift-1 0 drift.yml --check --diff
[[ "$play_changed" == "0" ]] || die "drift.yml reported changed=$play_changed on a converged host"
record "drift.yml --check --diff on a converged host" "pass (changed=0)" "$play_seconds"
play drift-refuse fail drift.yml
grep -q 'PLAY \[Prepare Ferrum hosts\]' "$work/drift-refuse.log" && die "drift.yml without --check went on to converge"
record "drift.yml without --check refuses" pass "$play_seconds"

# 4. Drift is detected, not applied, then repaired.
in_target sh -c 'echo FERRUM_LOG_LEVEL=\"debug\" >> /etc/ferrum/ferrum-edge.env'
play drift-2 0 drift.yml --check --diff
[[ "$play_changed" -ge 1 ]] || die "drift.yml missed a modified env file"
in_target grep -q 'FERRUM_LOG_LEVEL="debug"' /etc/ferrum/ferrum-edge.env || die "check mode modified the host"
play site-3 0 site.yml
in_target grep -q 'FERRUM_LOG_LEVEL="debug"' /etc/ferrum/ferrum-edge.env && die "site.yml did not repair drift"
record "drift detected by drift.yml (changed=$play_changed), host untouched, repaired by site.yml" pass "$play_seconds"

# 4b. A run that ended after it installed something and before the restart or the reload: the files are
# the pinned ones, so no task changes, and Edge still runs with the previous ones. verify.yml refuses
# that, and the next site.yml restarts or reloads Edge.
edge_pid() { in_target systemctl show -p MainPID --value ferrum-edge.service; }
wait_ready() {
  for _ in $(seq 1 60); do
    [[ "$(http_code http://127.0.0.1:9000/health)" == "200" ]] && return 0
    sleep 0.5
  done
  die "$1: /health not 200"
}
route_is() { # route_is <HTTP status> <message>: of the route of resources.valid.yaml
  local code
  for _ in $(seq 1 20); do
    code=$(http_code http://127.0.0.1:8000/bastion-it)
    [[ "$code" == "$1" ]] && return 0
    sleep 0.5
  done
  die "$2 (HTTP $code)"
}
# reported <log name> <text>: the play printed it. Ansible wraps a long message over several lines.
reported() { tr -s '[:space:]' ' ' <"$work/$1.log" | grep -F -- "$2" >/dev/null; }
repaired() { # repaired <log name> <reason>: site.yml restarts the outdated Edge and names the reason
  local before
  before=$(edge_pid)
  play "$1" 0 site.yml
  reported "$1" "$2" || die "$1: site.yml did not report '$2'"
  # The restart and its reason; the installed files were the right ones already.
  [[ "$play_changed" == "2" ]] || die "$1: site.yml changed=$play_changed, expected only the restart"
  [[ "$(edge_pid)" != "$before" ]] || die "$1: site.yml did not restart the outdated Edge"
}
# settled <name> [args...]: verify.yml passes, and site.yml changes nothing and leaves Edge running
settled() {
  local before name=$1
  shift
  before=$(edge_pid)
  play "verify-$name" 0 verify.yml
  play "site-$name" 0 site.yml "$@"
  [[ "$play_changed" == "0" ]] || die "site-$name: site.yml changed=$play_changed"
  [[ "$(edge_pid)" == "$before" ]] || die "site-$name: site.yml restarted an Edge that is current"
}
# The binary: one trailing byte makes it another file that still runs.
# shellcheck disable=SC2016 # expanded in the target
in_target sh -ec '
  b=/usr/local/bin/ferrum-edge
  cp -p "$b" "$b.pinned"
  cp -p "$b" "$b.previous"
  printf "\n" >>"$b.previous"
  mv -f "$b.previous" "$b"
  systemctl restart ferrum-edge.service'
wait_ready "the previous binary"
in_target mv -f /usr/local/bin/ferrum-edge.pinned /usr/local/bin/ferrum-edge
play verify-outdated fail verify.yml
reported verify-outdated 'ferrum-edge.service is outdated: it runs another binary than /usr/local/bin/ferrum-edge' \
  || die "verify.yml did not refuse an Edge that runs another binary"
repaired site-outdated-binary 'it runs another binary than /usr/local/bin/ferrum-edge'
in_target cmp "/proc/$(edge_pid)/exe" /usr/local/bin/ferrum-edge || die "Edge does not run the installed binary"
# The settings: Edge starts with others, then the role's are written back.
in_target sh -ec '
  cp -p /etc/ferrum/ferrum-edge.env /root/ferrum-edge.env
  echo "FERRUM_LOG_LEVEL=\"debug\"" >>/etc/ferrum/ferrum-edge.env
  systemctl restart ferrum-edge.service'
wait_ready "the previous settings"
sleep 2 # the start is known to the second
in_target sh -c 'cat /root/ferrum-edge.env >/etc/ferrum/ferrum-edge.env'
repaired site-outdated-settings '/etc/ferrum/ferrum-edge.env was written after it started'
settled outdated-again
record "an Edge left on the previous binary (refused by verify.yml) or settings: restarted by site.yml (then changed=0)" \
  pass "$play_seconds"
# The settings again, but the time of the file says nothing (issue #173): the last complete deploy had
# others, and the one that ended early wrote the role's with an old time.
in_target cp -p /etc/ferrum/ferrum-edge.env /root/ferrum-edge.env
play site-previous-settings 0 site.yml -e '{"ferrum_edge_env": {"FERRUM_LOG_LEVEL": "debug"}}'
in_target sh -ec '
  touch -d "1 hour ago" /root/ferrum-edge.env
  mv -f /root/ferrum-edge.env /etc/ferrum/ferrum-edge.env'
play verify-backdated fail verify.yml
reported verify-backdated 'ferrum-edge.env changed since it started. Deploy again; that restarts it.' \
  || die "verify.yml did not refuse an Edge with the previous settings"
pid_before=$(edge_pid)
play drift-backdated 0 drift.yml --check --diff
[[ "$play_changed" == "2" ]] || die "drift.yml changed=$play_changed, expected the missed restart"
[[ "$(edge_pid)" == "$pid_before" ]] || die "drift.yml restarted Edge"
repaired site-backdated '/etc/ferrum/ferrum-edge.env changed since it started'
settled after-backdated
record "an Edge left on the previous settings while the file has an old time: refused by verify.yml, reported by drift.yml, restarted by site.yml (then changed=0)" \
  pass "$play_seconds"
# Somebody restarts Edge, and nothing else changed: no second restart.
in_target systemctl restart ferrum-edge.service
wait_ready "a restart by hand"
settled restarted-by-hand
record "an Edge that somebody restarted: verify.yml passes, site.yml does not restart it again (changed=0)" pass "$play_seconds"
# The resources document (issue #171): in place, but Edge was not told to read it again.
new_document=(-e "ferrum_edge_config_src=$work/resources.valid.yaml")
docker exec --interactive "$container" sh -ec '
  cat >/etc/ferrum/.resources.new
  chown root:ferrum /etc/ferrum/.resources.new
  chmod 0640 /etc/ferrum/.resources.new
  mv -f /etc/ferrum/.resources.new /etc/ferrum/resources.yaml' <"$work/resources.valid.yaml"
pid_before=$(edge_pid)
missed='/etc/ferrum/resources.yaml was written after its last start or reload'
play verify-missed-reload fail verify.yml
reported verify-missed-reload "ferrum-edge.service is outdated: $missed. Deploy again; that reloads it." \
  || die "verify.yml did not refuse an Edge that serves the previous document"
# Without a record, as on a host that an earlier version deployed.
in_target mv "$service_record" /root/service-record.json
play verify-missed-reload-no-record fail verify.yml
reported verify-missed-reload-no-record "$missed" || die "verify.yml needs the record to notice a missed reload"
in_target mv /root/service-record.json "$service_record"
play drift-missed-reload 0 drift.yml --check --diff "${new_document[@]}"
[[ "$play_changed" == "2" ]] || die "drift.yml changed=$play_changed, expected the missed reload"
[[ "$(http_code http://127.0.0.1:8000/bastion-it)" == "404" ]] || die "drift.yml reloaded Edge"
play site-missed-reload 0 site.yml "${new_document[@]}"
reported site-missed-reload "$missed; reloading it" || die "site.yml did not report the missed reload"
[[ "$play_changed" == "2" ]] || die "site.yml changed=$play_changed, expected only the reload"
[[ "$(edge_pid)" == "$pid_before" ]] || die "site.yml restarted Edge instead of reloading it"
route_is 502 "the document was not loaded"
settled reloaded "${new_document[@]}"
record "an Edge left on the previous resources document: refused by verify.yml (also without a record), reported by drift.yml, reloaded by site.yml (same PID, then changed=0)" \
  pass "$play_seconds"
# A host without a record, as an earlier version left it: the first run only writes the record.
in_target rm "$service_record"
settled no-record "${new_document[@]}"
[[ "$(in_target stat -c '%a %U %G' "$service_record")" == "600 root root" ]] || die "site.yml did not write the record again"
settled new-record "${new_document[@]}"
record "a current Edge without a record: verify.yml passes, site.yml writes the record and does not restart or reload it (changed=0)" \
  pass "$play_seconds"
# Another run replaces the document after Edge has read this run's and before this run has ended: here
# the health check's first request does, once Edge serves this run's document (it reloads in the
# background). If that does not happen, nothing is replaced, and site.yml succeeds: the test fails.
# This run must not record that Edge has read the other one.
in_target cp -p /etc/ferrum/resources.yaml /root/resources.other.yaml
docker exec --detach "$container" python3 -c '
import http.server, os, time, urllib.error, urllib.request
def route_is_gone():
    try:
        urllib.request.urlopen("http://127.0.0.1:8000/bastion-it", timeout=2)
    except urllib.error.HTTPError as e:
        return e.code == 404
    except OSError:
        pass
    return False
class Health(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            if route_is_gone():
                os.replace("/root/resources.other.yaml", "/etc/ferrum/resources.yaml")
                break
            time.sleep(0.2)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b"{\"ready\": true}")
http.server.HTTPServer(("127.0.0.1", 18999), Health).handle_request()'
play site-overtaken fail site.yml -e ferrum_edge_health_url=http://127.0.0.1:18999/health
reported site-overtaken 'Changed while this run restarted or reloaded ferrum-edge.service: /etc/ferrum/resources.yaml. Deploy again.' \
  || die "site.yml did not refuse a document that another run installed meanwhile"
route_is 404 "Edge does not serve the document of the run that reloaded it"
play verify-overtaken fail verify.yml
reported verify-overtaken 'Deploy again; that reloads it.' || die "verify.yml did not refuse an Edge that has not read the installed document"
pid_before=$(edge_pid)
play site-read-again 0 site.yml "${new_document[@]}"
reported site-read-again '/etc/ferrum/resources.yaml may have changed since its last start or reload; reloading it' \
  || die "site.yml did not report the document that Edge has not read"
[[ "$play_changed" == "2" ]] || die "site.yml changed=$play_changed, expected only the reload"
[[ "$(edge_pid)" == "$pid_before" ]] || die "site.yml restarted Edge instead of reloading it"
route_is 502 "the document that another run installed was not loaded"
settled after-overtaken "${new_document[@]}"
record "another run replaces the resources document while site.yml waits for Edge: site.yml fails, verify.yml refuses Edge, the next site.yml reloads it (then changed=0)" \
  pass "$play_seconds"
play site-empty-document 0 site.yml
route_is 404 "the empty document was not loaded"

# 5. Resources document: validated before the swap, applied with SIGHUP (same PID).
pid_before=$(in_target systemctl show -p MainPID --value ferrum-edge.service)
play site-invalid fail site.yml -e "ferrum_edge_config_src=$work/resources.invalid.yaml"
# The candidate's validation (a private copy, every run) refuses it before the swap.
last_task=$(grep -E '^TASK \[' "$work/site-invalid.log" | grep -v 'Remove the private file' | tail -1)
[[ "$last_task" == "TASK [ferrum_edge : Validate the resources document]"* ]] \
  || die "invalid document was not refused by validate (last task: $last_task)"
in_target grep -q 'proxies: 0' /etc/ferrum/resources.yaml || die "live document changed after a failed validation"
record "invalid resources document refused by ferrum-edge validate; live file kept" pass "$play_seconds"
play site-resources 0 site.yml -e "ferrum_edge_config_src=$work/resources.valid.yaml"
grep -q 'RUNNING HANDLER \[ferrum_edge : Reload ferrum-edge\]' "$work/site-resources.log" || die "reload handler did not run"
pid_after=$(in_target systemctl show -p MainPID --value ferrum-edge.service)
[[ "$pid_before" == "$pid_after" ]] || die "resources change restarted Edge ($pid_before -> $pid_after) instead of reloading"
route_is 502 "new route not served after reload"
record "valid resources document installed and hot-reloaded (SIGHUP, same PID, new route answers 502 from closed backend)" \
  "pass (changed=$play_changed)" "$play_seconds"

# 6. Upgrade playbook: refuses a replaced/conflicting data directory before product roles run (Sol F3),
# then succeeds at the same version (health-gated no-op).
saved_edge_id=$(in_target cat /var/lib/ferrum/.bastion-id)
in_target sh -c 'echo 00000000000000000000000000000000 > /var/lib/ferrum/.bastion-id'
play upgrade-bad-id fail upgrade.yml -e "ferrum_edge_config_src=$work/resources.valid.yaml"
grep -q 'data directory ownership check failed' "$work/upgrade-bad-id.log" || die "upgrade.yml did not refuse mismatched .bastion-id"
in_target python3 -c 'import json, sys; assert json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]["id"] == sys.argv[1]' "$saved_edge_id" \
  || die "upgrade.yml overwrote established binding on mismatch"
in_target sh -c "printf '%s\n' '$saved_edge_id' > /var/lib/ferrum/.bastion-id"
record "upgrade.yml refuses mismatched .bastion-id before touching host (established binding intact)" pass "$play_seconds"

# Round-55 Sol F5 & Round-56 Sol F4/F11: upgrade.yml must refuse (a) an existing unowned directory
# for a newly added product even if an unmanaged systemd unit references it, and (b) root '/' as
# a data directory, in Play 1 BEFORE any product role can chown/chmod it.
in_target sh -c 'mkdir -p /var/lib/unowned-nexus && chmod 0700 /var/lib/unowned-nexus && touch /var/lib/unowned-nexus/foreign.db'
in_target sh -c 'printf "[Service]\nExecStart=/usr/bin/docker run --volume /var/lib/unowned-nexus:/app/data img\n" > /etc/systemd/system/ferrum-nexus.service'
cat >"$work/inventory-add-nexus.yml" <<EOF
all:
  children:
    ferrum_edge:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
      children:
        ferrum_cp:
        ferrum_dp:
    ferrum_foundry:
    ferrum_nexus:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
EOF
rc=0
(cd "$bundle" && ansible-playbook -i "$work/inventory-add-nexus.yml" playbooks/upgrade.yml \
  -e "ferrum_edge_config_src=$work/resources.valid.yaml" \
  -e "ferrum_nexus_data_dir=/var/lib/unowned-nexus") >"$work/upgrade-unowned-new-product.log" 2>&1 || rc=$?
[[ $rc -ne 0 ]] || die "upgrade.yml succeeded despite existing unowned directory (with unmanaged unit) for newly added product!"
grep -q 'data directory ownership check failed' "$work/upgrade-unowned-new-product.log" \
  || { tail -30 "$work/upgrade-unowned-new-product.log" >&2; die "upgrade.yml did not refuse unowned new-product directory in preflight"; }
[[ "$(in_target stat -c '%a %U %G' /var/lib/unowned-nexus)" == "700 root root" ]] \
  || die "upgrade.yml modified ownership/mode of unowned new-product directory!"
in_target rm -rf /var/lib/unowned-nexus /etc/systemd/system/ferrum-nexus.service

rc=0
root_stat_before=$(in_target stat -c '%a %U %G' /)
(cd "$bundle" && ansible-playbook -i "$work/inventory-add-nexus.yml" playbooks/upgrade.yml \
  -e "ferrum_edge_config_src=$work/resources.valid.yaml" \
  -e "ferrum_nexus_data_dir=/") >"$work/upgrade-root-dir.log" 2>&1 || rc=$?
[[ $rc -ne 0 ]] || die "upgrade.yml succeeded with ferrum_nexus_data_dir=/!"
grep -q 'data directory ownership check failed' "$work/upgrade-root-dir.log" \
  || { tail -30 "$work/upgrade-root-dir.log" >&2; die "upgrade.yml did not refuse root '/' in preflight"; }
[[ "$(in_target stat -c '%a %U %G' /)" == "$root_stat_before" ]] \
  || die "upgrade.yml modified ownership/mode of '/'!"
record "upgrade.yml refuses unowned new-product dir (even with unmanaged unit) and root '/' before any chown/chmod" pass "1.0"

play upgrade-1 0 upgrade.yml -e "ferrum_edge_config_src=$work/resources.valid.yaml"
[[ "$play_changed" == "0" ]] || die "upgrade.yml at the same version changed=$play_changed"
record "upgrade.yml (serial, health gate, same version)" "pass (changed=0)" "$play_seconds"

# 7. Removal: refused without confirmation or with changed dataDirs, then removes what Bastion installed (data kept).
play remove-refuse fail remove.yml
grep -q 'PLAY \[Remove Ferrum' "$work/remove-refuse.log" && die "remove.yml without confirmation went on to remove"
in_target test -f /usr/local/bin/ferrum-edge || die "remove.yml without confirmation removed files"
record "remove.yml without confirmation refuses" pass "$play_seconds"
in_target sh -c 'mkdir -p /var/lib/unowned-shared && touch /var/lib/unowned-shared/keep.txt'
play remove-changed-datadir fail remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true -e ferrum_edge_state_dir=/var/lib/unowned-shared
grep -q 'PLAY \[Remove Ferrum' "$work/remove-changed-datadir.log" && die "remove.yml with changed ferrum_edge_state_dir went on to remove"
in_target test -f /var/lib/unowned-shared/keep.txt || die "remove.yml deleted an unowned directory when ferrum_edge_state_dir changed"
in_target test -f /usr/local/bin/ferrum-edge || die "remove.yml mutated host despite mismatched dataDirs"
in_target rm -rf /var/lib/unowned-shared
record "remove.yml refuses changed ferrum_edge_state_dir before any mutation (unowned directory untouched)" pass "$play_seconds"
in_target touch "$service_record.tmp" # as of a run that was killed while it wrote the record
play remove-1 0 remove.yml -e bastion_remove_confirm=ansible
for path in /usr/local/bin/ferrum-edge /etc/systemd/system/ferrum-edge.service /etc/ferrum \
  /etc/sysctl.d/90-ferrum-bastion.conf /etc/security/limits.d/90-ferrum-bastion.conf /var/cache/ferrum-bastion; do
  in_target test ! -e "$path" || die "remove.yml left $path"
done
in_target test -d /var/lib/ferrum || die "remove.yml deleted data without bastion_remove_data=true"
[[ "$(in_target systemctl show -p LoadState --value ferrum-edge.service)" == "not-found" ]] || die "unit still loaded"
record "remove.yml -e bastion_remove_confirm=ansible (files, unit, ownership record gone; /var/lib/ferrum kept)" \
  "pass (changed=$play_changed)" "$play_seconds"
in_target python3 -c '
import json
m = json.load(open("/var/lib/ferrum/.bastion-kept.json"))
assert (m["kind"], m["stack"], m["environment"], m["target"]) == ("KeptData", "it", "ansible", "vm-it"), m
' || die "remove.yml did not mark the kept data as this stack/target'\''s"

# 7b. A host without a record that holds a Ferrum install Bastion did not make is refused before any
# change: here a standalone configuration file next to the kept data.
in_target sh -c 'mkdir -p /etc/ferrum && echo "FERRUM_MODE=file" > /etc/ferrum/ferrum-edge.env'
play site-standalone fail site.yml
grep -q '/etc/ferrum/ferrum-edge.env' "$work/site-standalone.log" || die "the standalone install was not refused by ferrum_host"
[[ "$play_changed" == "0" ]] || die "site.yml changed=$play_changed on a host with an unrecorded install"
in_target test ! -e /etc/ferrum/bastion.json || die "site.yml recorded an unrecorded install as managed"
record "site.yml refuses a host without a record that holds an unrecorded Ferrum install (changed=0, no record written)" \
  pass "$play_seconds"

# 7c. Data kept by this stack's own removal (including an older identity-less kept marker without
# id/realpath/.bastion-id, Round-55 Sol F7) is taken back without bastion_adopt_host; marker is
# consumed only after bastion.json is updated to status=bound. Then remove again (data kept) so
# step 8 starts from the same host state.
in_target rm -rf /etc/ferrum /var/lib/ferrum/.bastion-id
in_target python3 -c '
import json
p = "/var/lib/ferrum/.bastion-kept.json"
m = json.load(open(p))
m.pop("id", None)
m.pop("realpath", None)
open(p, "w").write(json.dumps(m, indent=2, sort_keys=True) + "\n")
'
play site-kept 0 site.yml
in_target test ! -e /var/lib/ferrum/.bastion-kept.json || die "site.yml left the kept-data marker"
in_target python3 -c '
import json, re
r = json.load(open("/etc/ferrum/bastion.json"))
assert (r["stack"], r["environment"], r["target"], r["ownership"]) == ("it", "ansible", "vm-it", "managed"), r
b = r.get("dataDirBindings", {}).get("edge", {})
assert b.get("status") == "bound" and re.fullmatch(r"[0-9a-f]{32}", b.get("id", "")), b
assert open("/var/lib/ferrum/.bastion-id").read().strip() == b["id"]
' || die "site.yml did not record bound .bastion-id after taking back older kept data"
record "site.yml takes back older kept data (mints .bastion-id, records bound, then removes kept marker)" "pass (changed=$play_changed)" "$play_seconds"
# Round-56 Sol F6: simulate an interrupted take-back right after installing .bastion-id (bastion.json
# still status="binding" with that id, older identity-less .bastion-kept.json still on disk) and verify
# retrying site.yml finishes promoting to bound and unlinks .bastion-kept.json cleanly.
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
tok = r["dataDirBindings"]["edge"]["id"]
r["dataDirBindings"]["edge"]["status"] = "binding"
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
open("/var/lib/ferrum/.bastion-kept.json", "w").write(json.dumps({
    "apiVersion": "bastion.ferrumedge.com/v1alpha1",
    "environment": "ansible",
    "kind": "KeptData",
    "managedBy": "ferrum-bastion",
    "stack": "it",
    "target": "vm-it",
}, indent=2, sort_keys=True) + "\n")
assert open("/var/lib/ferrum/.bastion-id").read().strip() == tok
'
play site-resume-binding 0 site.yml
in_target test ! -e /var/lib/ferrum/.bastion-kept.json || die "resumed binding left .bastion-kept.json behind"
in_target python3 -c '
import json
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound", b
' || die "resumed binding did not promote status to bound"
record "site.yml resumes interrupted kept-data take-back cleanly (binding -> bound, marker removed)" pass "$play_seconds"
# Round-57 Opus F1 & Sol F1:
# (a) Crash after writing status="binding" with dev/ino/via="legacy_unit" and BEFORE installing .bastion-id
#     on a populated Era-3 directory -> plain site.yml retry installs .bastion-id and promotes to bound!
# (b) Crash after writing status="binding" with dev/ino/via="kept" and BEFORE installing .bastion-id,
#     followed by an empty replacement directory (unmounted volume) -> site.yml retry REFUSES!
in_target sh -c 'rm -f /var/lib/ferrum/.bastion-id && printf "era3-resume\n" > /var/lib/ferrum/resume.db'
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
st = os.stat("/var/lib/ferrum")
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {
    "configured": "/var/lib/ferrum",
    "realpath": "/var/lib/ferrum",
    "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "status": "binding",
    "dev": st.st_dev,
    "ino": st.st_ino,
    "via": "legacy_unit",
}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
play site-resume-era3-pretoken 0 site.yml
in_target python3 -c '
import json
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound" and b.get("id") == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", b
assert "dev" not in b and "ino" not in b and "via" not in b, b
assert open("/var/lib/ferrum/.bastion-id").read().strip() == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
assert open("/var/lib/ferrum/resume.db").read().strip() == "era3-resume"
' || die "pre-token Era-3 binding resume did not complete cleanly"
in_target rm -f /var/lib/ferrum/resume.db
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
st = os.stat("/var/lib/ferrum")
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {
    "configured": "/var/lib/ferrum",
    "realpath": "/var/lib/ferrum",
    "id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
    "status": "binding",
    "dev": st.st_dev,
    "ino": st.st_ino,
    "via": "kept",
}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
in_target mv /var/lib/ferrum /var/lib/ferrum-saved-kept
in_target mkdir -p /var/lib/ferrum
play site-resume-empty-replacement fail site.yml
in_target python3 -c '
import json
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "binding" and b.get("id") == "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", b
' || die "site.yml bound an empty replacement directory during interrupted binding resume!"
in_target rmdir /var/lib/ferrum
in_target mv /var/lib/ferrum-saved-kept /var/lib/ferrum
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {
    "configured": "/var/lib/ferrum",
    "realpath": "/var/lib/ferrum",
    "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "status": "bound",
}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
record "site.yml resumes pre-token Era-3 binding on original dir and refuses empty replacement dir" pass "$play_seconds"
# Round-58 Sol F1 & F7: interrupted via=="empty" binding with a restored foreign file is refused;
# a leftover verified regular stage_file on the matching empty directory resumes cleanly on site.yml.
in_target mv /var/lib/ferrum /var/lib/ferrum-saved-f7
in_target mkdir -p /var/lib/ferrum
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
st = os.stat("/var/lib/ferrum")
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {
    "configured": "/var/lib/ferrum",
    "realpath": "/var/lib/ferrum",
    "id": "dddddddddddddddddddddddddddddddd",
    "status": "binding",
    "dev": st.st_dev,
    "ino": st.st_ino,
    "via": "empty",
    "stage_file": ".bastion-id.tmp.0123456789abcdef",
}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
in_target sh -c 'printf "restored\n" > /var/lib/ferrum/restored.db'
play site-resume-empty-restored fail site.yml
in_target rm -f /var/lib/ferrum/restored.db
in_target sh -c 'printf "partial\n" > /var/lib/ferrum/.bastion-id.tmp.0123456789abcdef'
play site-resume-empty-stage 0 site.yml
in_target python3 -c '
import json, os
b = json.load(open("/etc/ferrum/bastion.json"))["dataDirBindings"]["edge"]
assert b.get("status") == "bound" and b.get("id") == "dddddddddddddddddddddddddddddddd", b
assert "stage_file" not in b and "dev" not in b and "ino" not in b and "via" not in b, b
assert open("/var/lib/ferrum/.bastion-id").read().strip() == "dddddddddddddddddddddddddddddddd"
assert not os.path.exists("/var/lib/ferrum/.bastion-id.tmp.0123456789abcdef")
' || die "leftover journaled stage_file did not resume cleanly on site.yml"
in_target rm -rf /var/lib/ferrum
in_target mv /var/lib/ferrum-saved-f7 /var/lib/ferrum
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["dataDirBindings"]["edge"] = {
    "configured": "/var/lib/ferrum",
    "realpath": "/var/lib/ferrum",
    "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    "status": "bound",
}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
record "site.yml refuses restored file on via==empty binding and resumes leftover journaled stage_file cleanly" pass "$play_seconds"
# Round-58 Sol F3: adding unrecorded ferrum_foundry to an already-managed Edge host refuses unmanaged
# Foundry artifacts, and a failed Foundry secret check never adds ferrum_foundry to bastion.json.groups.
cat >"$work/edge-plus-foundry-inv.yml" <<EOF
all:
  vars:
    ferrum_container_runtime_install: false
    ferrum_container_runtime_engine: podman
  children:
    ferrum_edge:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
    ferrum_foundry:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
EOF
in_target sh -c 'printf "UNMANAGED=1\n" > /etc/ferrum/ferrum-foundry.env'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-unmanaged-foundry.log" 2>&1 \
  && die "site.yml did not refuse unmanaged Foundry artifact on managed Edge host"
grep -q 'unmanaged artifact' "$work/site-unmanaged-foundry.log" || { tail -30 "$work/site-unmanaged-foundry.log" >&2; die "unexpected error for unmanaged Foundry check"; }
in_target rm -f /etc/ferrum/ferrum-foundry.env
in_target ln -sf /usr/bin/true /usr/bin/podman
(cd "$bundle" && env -u BASTION_SECRET_FOUNDRY_TRUSTED_PROXY -u BASTION_SECRET_FOUNDRY_BFF_TOKEN ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) \
  >"$work/site-foundry-missing-secret.log" 2>&1 \
  && die "site.yml succeeded despite missing Foundry secret"
grep -q 'Ferrum Foundry needs' "$work/site-foundry-missing-secret.log" || { tail -30 "$work/site-foundry-missing-secret.log" >&2; die "expected Foundry secret assertion failure"; }
in_target python3 -c '
import json
r = json.load(open("/etc/ferrum/bastion.json"))
assert "ferrum_foundry" not in r.get("groups", []), r
' || die "failed Foundry deploy added ferrum_foundry to bastion.json.groups!"
# Round-59 Sol F1: exact-runtime Podman container collision check (existing container refused;
# runtime/daemon error fails closed) before recording ferrum_foundry.
in_target python3 -c '
import os
if os.path.lexists("/usr/bin/podman"):
    os.unlink("/usr/bin/podman")
open("/usr/bin/podman", "w").write("#!/usr/bin/python3\nimport sys\nprint(\"[{\\\"Name\\\":\\\"ferrum-foundry\\\"}]\")\nsys.exit(0)\n")
os.chmod("/usr/bin/podman", 0o755)
'
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-foundry-podman-collision.log" 2>&1 \
  && die "site.yml did not refuse existing Podman ferrum-foundry container"
grep -q 'container ferrum-foundry (podman)' "$work/site-foundry-podman-collision.log" || { tail -30 "$work/site-foundry-podman-collision.log" >&2; die "expected Podman container collision error"; }
in_target python3 -c '
import os
open("/usr/bin/podman", "w").write("#!/bin/sh\necho \"Cannot connect to podman socket\" >&2\nexit 125\n")
os.chmod("/usr/bin/podman", 0o755)
'
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-foundry-podman-err.log" 2>&1 \
  && die "site.yml did not fail closed on Podman container inspect error"
grep -q 'could not verify whether container' "$work/site-foundry-podman-err.log" || { tail -30 "$work/site-foundry-podman-err.log" >&2; die "expected Podman inspect error refusal"; }
in_target rm -f /usr/bin/podman
in_target python3 -c '
import json
r = json.load(open("/etc/ferrum/bastion.json"))
assert "ferrum_foundry" not in r.get("groups", []), r
' || die "refused Podman Foundry deploy recorded ferrum_foundry in bastion.json!"
# Round-60 Sol F1 & F6: Foundry refuses DOCKER_HOST in ferrum_foundry_env, refuses systemd drop-in
# runtime-context overrides, and STILL probes Podman for unrelated container collisions when an
# already-owned Docker Foundry deployment switches to Podman.
in_target ln -sf /usr/bin/true /usr/bin/podman
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml \
    -e '{"ferrum_foundry_env": {"DOCKER_HOST": "unix:///run/other-docker.sock"}}') >"$work/site-foundry-docker-host-env.log" 2>&1 \
  && die "site.yml did not refuse DOCKER_HOST in ferrum_foundry_env"
grep -q 'container-runtime context' "$work/site-foundry-docker-host-env.log" || { tail -30 "$work/site-foundry-docker-host-env.log" >&2; die "expected runtime-context env refusal"; }
in_target sh -c 'mkdir -p /etc/systemd/system/ferrum-foundry.service.d && printf "[Service]\nEnvironment=DOCKER_HOST=unix:///run/other.sock\n" > /etc/systemd/system/ferrum-foundry.service.d/ctx.conf && systemctl daemon-reload'
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-foundry-dropin-ctx.log" 2>&1 \
  && die "site.yml did not refuse systemd drop-in overriding DOCKER_HOST"
grep -q 'systemd drop-in overrides container runtime' "$work/site-foundry-dropin-ctx.log" || { tail -30 "$work/site-foundry-dropin-ctx.log" >&2; die "expected drop-in runtime context refusal"; }
# Astra R1 F5 & R2 F3 (deploy): spaced systemd directive + wildcard optional EnvironmentFile= in a drop-in.
in_target sh -c 'mkdir -p /etc/ferrum/runtime.d && printf "DOCKER_HOST=unix:///run/wild.sock\n" > /etc/ferrum/runtime.d/10-ctx.env && printf "[Service]\nEnvironmentFile = -/etc/ferrum/runtime.d/*.env\n" > /etc/systemd/system/ferrum-foundry.service.d/ctx.conf && systemctl daemon-reload'
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-foundry-dropin-wildcard.log" 2>&1 \
  && die "site.yml did not refuse wildcard EnvironmentFile drop-in overriding DOCKER_HOST"
grep -q 'systemd drop-in overrides container runtime' "$work/site-foundry-dropin-wildcard.log" || { tail -30 "$work/site-foundry-dropin-wildcard.log" >&2; die "expected wildcard drop-in runtime context refusal"; }
in_target sh -c 'rm -rf /etc/systemd/system/ferrum-foundry.service.d /etc/ferrum/runtime.d && systemctl daemon-reload'
# Astra R1 F3: already-owned legacy Foundry whose primary EnvironmentFile sets DOCKER_HOST
# (with no args/env recorded in bastion.json) must refuse redeploy onto the default daemon.
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = sorted(set(r.get("groups", [])) | {"ferrum_foundry"})
r["containers"] = {"foundry": {"runtime": "/usr/bin/podman", "name": "ferrum-foundry"}}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
in_target sh -c 'mkdir -p /etc/ferrum-foundry && printf "DOCKER_HOST=unix:///run/legacy-dedicated.sock\n" > /etc/ferrum-foundry/ferrum-foundry.env && cat >/etc/systemd/system/ferrum-foundry.service <<"UNIT"
[Service]
EnvironmentFile=/etc/ferrum-foundry/ferrum-foundry.env
ExecStart=/usr/bin/podman run --rm --name ferrum-foundry img
UNIT
systemctl daemon-reload'
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-foundry-legacy-primary-env.log" 2>&1 \
  && die "site.yml allowed legacy primary-env DOCKER_HOST Foundry to redeploy onto default daemon"
grep -q 'non-default or ambiguous container runtime context' "$work/site-foundry-legacy-primary-env.log" || { tail -30 "$work/site-foundry-legacy-primary-env.log" >&2; die "expected legacy primary-env runtime context refusal"; }
in_target sh -c 'rm -rf /etc/ferrum-foundry /etc/systemd/system/ferrum-foundry.service && systemctl daemon-reload'
# Round-60 Sol F6: already-owned Docker Foundry switching to Podman must refuse existing Podman container.
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = sorted(set(r.get("groups", [])) | {"ferrum_foundry"})
r["containers"] = {"foundry": {"runtime": "/usr/bin/docker", "name": "ferrum-foundry"}}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
if os.path.lexists("/usr/bin/podman"):
    os.unlink("/usr/bin/podman")
open("/usr/bin/podman", "w").write("#!/usr/bin/python3\nimport sys\nprint(\"[{\\\"Name\\\":\\\"ferrum-foundry\\\"}]\")\nsys.exit(0)\n")
os.chmod("/usr/bin/podman", 0o755)
'
(cd "$bundle" && BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=test-proxy-secret BASTION_SECRET_FOUNDRY_BFF_TOKEN=test-bff-token \
  ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/site.yml) >"$work/site-foundry-runtime-switch-collision.log" 2>&1 \
  && die "site.yml allowed owned Docker Foundry switching to Podman to clobber existing Podman container"
grep -q 'does not match the previously owned container identity' "$work/site-foundry-runtime-switch-collision.log" || { tail -30 "$work/site-foundry-runtime-switch-collision.log" >&2; die "expected runtime-switch container collision refusal"; }
in_target rm -f /usr/bin/podman
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = [g for g in r.get("groups", []) if g != "ferrum_foundry"]
r.pop("containers", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
record "site.yml refuses unmanaged Foundry files/Podman containers/inspect errors, runtime-context overrides, and runtime-switch collisions without recording ferrum_foundry" pass "1.0"
# Round-59 Sol F3 & Opus F1: adding unrecorded ferrum_nexus to a managed Edge host refuses unmanaged
# Nexus artifacts, and a failed Nexus secret check never adds ferrum_nexus or pending nexus dataDir.
cat >"$work/edge-plus-nexus-inv.yml" <<EOF
all:
  vars:
    ferrum_container_runtime_install: false
    ferrum_container_runtime_engine: podman
    ferrum_nexus_image: registry.example.com/ferrum/ferrum-nexus@sha256:0000000000000000000000000000000000000000000000000000000000000000
    ferrum_nexus_public_url: https://portal.example.com
  children:
    ferrum_edge:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
    ferrum_nexus:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
EOF
in_target sh -c 'printf "UNMANAGED_NEXUS=1\n" > /etc/ferrum/ferrum-nexus.env'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-nexus-inv.yml" playbooks/site.yml) >"$work/site-unmanaged-nexus.log" 2>&1 \
  && die "site.yml did not refuse unmanaged Nexus artifact on managed Edge host"
grep -q 'unmanaged artifact' "$work/site-unmanaged-nexus.log" || { tail -30 "$work/site-unmanaged-nexus.log" >&2; die "unexpected error for unmanaged Nexus check"; }
in_target rm -f /etc/ferrum/ferrum-nexus.env
in_target ln -sf /usr/bin/true /usr/bin/podman
(cd "$bundle" && env -u BASTION_SECRET_NEXUS_SECRET_KEY -u BASTION_SECRET_NEXUS_BOOTSTRAP_TOKEN ansible-playbook -i "$work/edge-plus-nexus-inv.yml" playbooks/site.yml) \
  >"$work/site-nexus-missing-secret.log" 2>&1 \
  && die "site.yml succeeded despite missing Nexus secret"
in_target rm -f /usr/bin/podman
grep -q 'Ferrum Nexus needs' "$work/site-nexus-missing-secret.log" || { tail -30 "$work/site-nexus-missing-secret.log" >&2; die "expected Nexus secret assertion failure"; }
in_target python3 -c '
import json
r = json.load(open("/etc/ferrum/bastion.json"))
assert "ferrum_nexus" not in r.get("groups", []), r
assert "nexus" not in r.get("dataDirs", {}), r
assert "nexus" not in r.get("dataDirBindings", {}), r
' || die "failed Nexus deploy recorded ferrum_nexus or pending nexus binding in bastion.json!"
# Round-60 Sol F3 & F5: legacy 2066138-era group+pending record with independent Nexus unit/env
# is refused by BOTH site.yml and remove.yml without touching ferrum-nexus.env; site.yml also
# refuses bastion_allowed_nexus_hosts mismatches before touching the host.
in_target sh -c 'printf "[Service]\nExecStart=/usr/bin/docker run --volume /srv/nexus:/app/data img\n" > /etc/systemd/system/ferrum-nexus.service && printf "NEXUS_SECRET_KEY=keep-independent\n" > /etc/ferrum/ferrum-nexus.env && systemctl daemon-reload'
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = sorted(set(r.get("groups", [])) | {"ferrum_nexus"})
r.setdefault("dataDirBindings", {})["nexus"] = {"configured": "/var/lib/ferrum-nexus", "realpath": "/var/lib/ferrum-nexus", "id": None, "status": "pending"}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-nexus-inv.yml" playbooks/site.yml) >"$work/site-legacy-pending-nexus.log" 2>&1 \
  && die "site.yml trusted legacy ferrum_nexus+pending record over independent Nexus"
grep -q 'unmanaged artifact' "$work/site-legacy-pending-nexus.log" || { tail -30 "$work/site-legacy-pending-nexus.log" >&2; die "expected unmanaged artifact refusal for legacy pending nexus"; }
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-nexus-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) >"$work/remove-legacy-pending-nexus.log" 2>&1 \
  && die "remove.yml removed independent Nexus under legacy ferrum_nexus+pending record"
grep -q 'unfinalized pending binding' "$work/remove-legacy-pending-nexus.log" || { tail -30 "$work/remove-legacy-pending-nexus.log" >&2; die "expected unfinalized pending refusal on remove.yml"; }
in_target grep -q 'NEXUS_SECRET_KEY=keep-independent' /etc/ferrum/ferrum-nexus.env || die "remove.yml damaged independent ferrum-nexus.env"
in_target sh -c 'rm -f /etc/systemd/system/ferrum-nexus.service /etc/ferrum/ferrum-nexus.env && systemctl daemon-reload'
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = [g for g in r.get("groups", []) if g != "ferrum_nexus"]
r.get("dataDirBindings", {}).pop("nexus", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-nexus-inv.yml" playbooks/site.yml -e '{"bastion_allowed_nexus_hosts": []}') \
  >"$work/site-disallowed-nexus-host.log" 2>&1 \
  && die "site.yml did not refuse ferrum_nexus host outside bastion_allowed_nexus_hosts"
grep -q 'bastion_allowed_nexus_hosts' "$work/site-disallowed-nexus-host.log" || { tail -30 "$work/site-disallowed-nexus-host.log" >&2; die "expected bastion_allowed_nexus_hosts refusal"; }
record "site.yml refuses unmanaged/legacy-pending Nexus and bastion_allowed_nexus_hosts mismatches without recording ferrum_nexus/pending binding" pass "1.0"
# Round-59 Sol F2: container-backed unit removal must fail closed when container runtime is
# unreachable (e.g., Docker live restore) or reports container still running, keeping files/record.
in_target sh -c 'cat >/usr/local/bin/fake-docker <<"SH"
#!/bin/sh
echo "Cannot connect to the Docker daemon at unix:///var/run/docker.sock" >&2
exit 1
SH
chmod +x /usr/local/bin/fake-docker
cat >/etc/systemd/system/ferrum-foundry.service <<"UNIT"
[Unit]
Description=Fake container-backed Foundry for remove runtime check
[Service]
Type=oneshot
ExecStart=/usr/local/bin/fake-docker run --rm --name ferrum-foundry img
ExecStop=/usr/local/bin/fake-docker stop --time 5 ferrum-foundry
UNIT
systemctl daemon-reload
printf "FOUNDRY=1\n" > /etc/ferrum/ferrum-foundry.env'
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = sorted(set(r.get("groups", [])) | {"ferrum_foundry"})
r["containers"] = {"foundry": {"runtime": "/usr/local/bin/fake-docker", "name": "ferrum-foundry"}}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-daemon-down.log" 2>&1 \
  && die "remove.yml succeeded despite unreachable container runtime!"
grep -q 'could not verify state of container' "$work/remove-container-daemon-down.log" || { tail -30 "$work/remove-container-daemon-down.log" >&2; die "expected container runtime error refusal"; }
in_target test -f /etc/systemd/system/ferrum-foundry.service || die "remove.yml deleted unit despite unreachable runtime"
in_target test -f /etc/ferrum/ferrum-foundry.env || die "remove.yml deleted env file despite unreachable runtime"
in_target test -f /etc/ferrum/bastion.json || die "remove.yml deleted bastion.json despite unreachable runtime"
in_target sh -c 'cat >/usr/local/bin/fake-docker <<"SH"
#!/bin/sh
echo "true"
exit 0
SH
chmod +x /usr/local/bin/fake-docker'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-still-running.log" 2>&1 \
  && die "remove.yml succeeded despite container still running!"
grep -q 'is still running' "$work/remove-container-still-running.log" || { tail -30 "$work/remove-container-still-running.log" >&2; die "expected still-running container refusal"; }
in_target test -f /etc/ferrum/ferrum-foundry.env || die "remove.yml deleted env file while container still running"
# Round-60 Sol F2: unit with dedicated DOCKER_HOST in EnvironmentFile/drop-in must be inspected
# against THAT DOCKER_HOST (not the healthy default socket) and persist that context in bastion.json.
in_target python3 -c '
import os
open("/usr/local/bin/fake-docker", "w").write(
    "#!/usr/bin/python3\nimport os, sys\n"
    "if os.environ.get(\"DOCKER_HOST\") == \"unix:///run/dedicated-live-restore.sock\":\n"
    "    sys.stderr.write(\"Cannot connect to the Docker daemon at unix:///run/dedicated-live-restore.sock\\n\")\n"
    "    sys.exit(1)\n"
    "sys.stderr.write(\"Error: No such container: ferrum-foundry\\n\")\n"
    "sys.exit(1)\n"
)
os.chmod("/usr/local/bin/fake-docker", 0o755)
'
in_target sh -c 'cat >/etc/systemd/system/ferrum-foundry.service <<"UNIT"
[Unit]
Description=Fake Foundry with dedicated DOCKER_HOST
[Service]
Type=oneshot
EnvironmentFile=/etc/ferrum/ferrum-foundry.env
ExecStart=/usr/local/bin/fake-docker run --rm --name ferrum-foundry img
ExecStop=/usr/local/bin/fake-docker stop --time 5 ferrum-foundry
UNIT
mkdir -p /etc/systemd/system/ferrum-foundry.service.d
printf "[Service]\nEnvironment=DOCKER_HOST=unix:///run/docker.sock\n" > /etc/systemd/system/ferrum-foundry.service.d/override.conf
systemctl daemon-reload
printf "DOCKER_HOST=unix:///run/dedicated-live-restore.sock\n" > /etc/ferrum/ferrum-foundry.env'
# Astra R1 F4: EnvironmentFile= in primary unit MUST beat later drop-in Environment= (systemd.exec(5)).
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-dedicated-host-down.log" 2>&1 \
  && die "remove.yml let drop-in Environment= override primary EnvironmentFile= DOCKER_HOST!"
grep -q 'dedicated-live-restore.sock' "$work/remove-container-dedicated-host-down.log" || { tail -30 "$work/remove-container-dedicated-host-down.log" >&2; die "expected dedicated DOCKER_HOST refusal"; }
in_target python3 -c '
import json
r = json.load(open("/etc/ferrum/bastion.json"))
assert r.get("containers", {}).get("foundry", {}).get("env", {}).get("DOCKER_HOST") == "unix:///run/dedicated-live-restore.sock", r
' || die "stop_and_disable_unit.yml did not persist unit DOCKER_HOST into bastion.json for retries"
# Astra R1 F5, R2 F3, R2 F4 & R2 F5 (remove): spaced wildcard optional EnvironmentFile=,
# UnsetEnvironment= precedence, and retry after optional wildcard disappears while unit remains.
in_target sh -c 'rm -f /etc/ferrum/ferrum-foundry.env && mkdir -p /etc/ferrum/remove-wild.d && printf "DOCKER_HOST=unix:///run/dedicated-live-restore.sock\n" > /etc/ferrum/remove-wild.d/10-sock.env && cat >/etc/systemd/system/ferrum-foundry.service <<"UNIT"
[Service]
Type=oneshot
ExecStart=/usr/local/bin/fake-docker run --rm --name ferrum-foundry img
UNIT
printf "[Service]\nEnvironmentFile = -/etc/ferrum/remove-wild.d/*.env\n" > /etc/systemd/system/ferrum-foundry.service.d/override.conf
systemctl daemon-reload'
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r.pop("containers", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-wildcard-host-down.log" 2>&1 \
  && die "remove.yml ignored spaced wildcard optional EnvironmentFile= DOCKER_HOST!"
grep -q 'dedicated-live-restore.sock' "$work/remove-container-wildcard-host-down.log" || { tail -30 "$work/remove-container-wildcard-host-down.log" >&2; die "expected wildcard dedicated DOCKER_HOST refusal"; }
# Astra R2 F5: if the optional wildcard file disappears before retry while the unit remains,
# remove.yml MUST still verify the persisted dedicated socket instead of overwriting it.
in_target rm -f /etc/ferrum/remove-wild.d/10-sock.env
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-wildcard-vanished-retry.log" 2>&1 \
  && die "remove.yml overwrote persisted DOCKER_HOST when optional wildcard file disappeared!"
grep -q 'dedicated-live-restore.sock' "$work/remove-container-wildcard-vanished-retry.log" || { tail -30 "$work/remove-container-wildcard-vanished-retry.log" >&2; die "expected persisted dedicated DOCKER_HOST refusal after optional file vanished"; }
# Astra R2 F4: UnsetEnvironment=DOCKER_HOST applies last (even after EnvironmentFile=),
# so a running container on the default daemon is detected instead of probing dedicated socket.
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r.pop("containers", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
open("/usr/local/bin/fake-docker", "w").write(
    "#!/usr/bin/python3\nimport os, sys\n"
    "if os.environ.get(\"DOCKER_HOST\"):\n"
    "    sys.stderr.write(\"Error: No such container: ferrum-foundry\\n\")\n"
    "    sys.exit(1)\n"
    "print(\"true\")\nsys.exit(0)\n"
)
os.chmod("/usr/local/bin/fake-docker", 0o755)
'
in_target sh -c 'printf "DOCKER_HOST=unix:///run/dedicated-live-restore.sock\n" > /etc/ferrum/remove-wild.d/10-sock.env && printf "[Service]\nEnvironmentFile = -/etc/ferrum/remove-wild.d/*.env\nUnsetEnvironment = DOCKER_HOST\n" > /etc/systemd/system/ferrum-foundry.service.d/override.conf && systemctl daemon-reload'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-unset-env-running.log" 2>&1 \
  && die "remove.yml ignored UnsetEnvironment=DOCKER_HOST and missed running container on default daemon!"
grep -q 'is still running' "$work/remove-container-unset-env-running.log" || { tail -30 "$work/remove-container-unset-env-running.log" >&2; die "expected still-running refusal after UnsetEnvironment=DOCKER_HOST"; }
# Restore dedicated-socket-down fake-docker and persisted context for the subsequent unit-deleted retry test.
in_target python3 -c '
import json, os
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["containers"] = {"foundry": {"runtime": "/usr/local/bin/fake-docker", "name": "ferrum-foundry", "env": {"DOCKER_HOST": "unix:///run/dedicated-live-restore.sock"}}}
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
open("/usr/local/bin/fake-docker", "w").write(
    "#!/usr/bin/python3\nimport os, sys\n"
    "if os.environ.get(\"DOCKER_HOST\") == \"unix:///run/dedicated-live-restore.sock\":\n"
    "    sys.stderr.write(\"Cannot connect to the Docker daemon at unix:///run/dedicated-live-restore.sock\\n\")\n"
    "    sys.exit(1)\n"
    "sys.stderr.write(\"Error: No such container: ferrum-foundry\\n\")\n"
    "sys.exit(1)\n"
)
os.chmod("/usr/local/bin/fake-docker", 0o755)
'
in_target sh -c 'rm -rf /etc/systemd/system/ferrum-foundry.service /etc/systemd/system/ferrum-foundry.service.d /etc/ferrum/remove-wild.d && systemctl daemon-reload'
(cd "$bundle" && ansible-playbook -i "$work/edge-plus-foundry-inv.yml" playbooks/remove.yml -e bastion_remove_confirm=ansible) \
  >"$work/remove-container-dedicated-host-retry.log" 2>&1 \
  && die "remove.yml retry after unit removal dropped persisted DOCKER_HOST context!"
grep -q 'dedicated-live-restore.sock' "$work/remove-container-dedicated-host-retry.log" || { tail -30 "$work/remove-container-dedicated-host-retry.log" >&2; die "expected persisted DOCKER_HOST refusal on retry"; }
in_target sh -c 'rm -f /etc/systemd/system/ferrum-foundry.service /etc/ferrum/ferrum-foundry.env /usr/local/bin/fake-docker && systemctl daemon-reload'
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r["groups"] = [g for g in r.get("groups", []) if g != "ferrum_foundry"]
r.pop("containers", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
record "remove.yml fails closed on unreachable/running container and dedicated unit DOCKER_HOST (persisted across retries)" pass "1.0"
# Round-58 Sol F8: RefuseManualStop=yes drop-in must cause remove.yml to fail BEFORE removing files,
# data, or bastion.json, and removal proceeds cleanly once the drop-in is removed.
in_target sh -c 'mkdir -p /etc/systemd/system/ferrum-edge.service.d && printf "[Unit]\nRefuseManualStop=yes\n" > /etc/systemd/system/ferrum-edge.service.d/refuse-stop.conf && systemctl daemon-reload'
play remove-refuse-stop fail remove.yml -e bastion_remove_confirm=ansible
[[ "$(in_target systemctl is-active ferrum-edge.service)" == "active" ]] || die "ferrum-edge.service should still be active after RefuseManualStop"
in_target test -f /usr/local/bin/ferrum-edge || die "remove.yml deleted binary despite stop refusal"
in_target test -f /etc/systemd/system/ferrum-edge.service || die "remove.yml deleted unit despite stop refusal"
in_target test -f /etc/ferrum/bastion.json || die "remove.yml deleted bastion.json despite stop refusal"
in_target sh -c 'rm -rf /etc/systemd/system/ferrum-edge.service.d && systemctl daemon-reload'
record "remove.yml fails closed on RefuseManualStop=yes without deleting unit, binary, or bastion.json" pass "$play_seconds"
# If writing a kept-data marker fails on a legacy host (bastion.json without dataDirs),
# remove.yml persists verified legacy dataDirs/dataDirBindings BEFORE deleting ferrum-edge.service
# and keeps bastion.json on the host so retrying after the unit is already gone still succeeds (Sol F3).
in_target python3 -c '
import json
p = "/etc/ferrum/bastion.json"
r = json.load(open(p))
r.pop("dataDirs", None)
r.pop("dataDirBindings", None)
open(p, "w").write(json.dumps(r, indent=2, sort_keys=True) + "\n")
'
in_target mkdir /var/lib/ferrum/.bastion-kept.json
play remove-2-interrupted fail remove.yml -e bastion_remove_confirm=ansible
in_target test ! -e /etc/systemd/system/ferrum-edge.service || die "expected ferrum-edge.service to be removed before marker failure"
in_target test -f /etc/ferrum/bastion.json || die "remove.yml deleted bastion.json before marking kept data"
in_target python3 -c '
import json, re
r = json.load(open("/etc/ferrum/bastion.json"))
assert r.get("dataDirs") == {"edge": "/var/lib/ferrum"}, r
b = r.get("dataDirBindings", {}).get("edge", {})
assert b.get("realpath") == "/var/lib/ferrum" and b.get("status") == "bound" and re.fullmatch(r"[0-9a-f]{32}", b.get("id", "")), b
' || die "legacy remove.yml did not persist dataDirs/dataDirBindings before unit deletion"
in_target rmdir /var/lib/ferrum/.bastion-kept.json
# Round-54 Sol F4: data-keeping removal must refuse a symlink at .bastion-kept.json without touching its target.
in_target sh -c 'printf "KEEP-ME\n" > /tmp/bastion-symlink-target && ln -s /tmp/bastion-symlink-target /var/lib/ferrum/.bastion-kept.json'
play remove-2-symlink-marker fail remove.yml -e bastion_remove_confirm=ansible
grep -q 'non-regular kept-data marker' "$work/remove-2-symlink-marker.log" || die "remove.yml did not refuse symlinked .bastion-kept.json"
[[ "$(in_target cat /tmp/bastion-symlink-target)" == "KEEP-ME" ]] || die "remove.yml overwrote symlink target via .bastion-kept.json!"
in_target rm -f /var/lib/ferrum/.bastion-kept.json /tmp/bastion-symlink-target
record "remove.yml persists legacy dataDirs before unit removal, keeps bastion.json on marker failure, and refuses symlinked .bastion-kept.json" pass "$play_seconds"
play remove-2 0 remove.yml -e bastion_remove_confirm=ansible
in_target test ! -e /etc/ferrum || die "second remove.yml left /etc/ferrum"
# Round-54 Sol F9: Foundry-only host preparation beside kept Edge data must NOT delete Edge's .bastion-kept.json!
cat >"$work/foundry-only-inv.yml" <<EOF
all:
  children:
    ferrum_foundry:
      hosts:
        it-edge:
          ansible_connection: community.docker.docker
          ansible_host: $container
          ansible_python_interpreter: /usr/bin/python3
EOF
cat >"$work/foundry-only-host.yml" <<'YAML'
- name: Prepare Foundry-only host beside kept Edge data
  hosts: ferrum_foundry
  roles:
    - role: ferrum_host
YAML
(cd "$bundle" && ansible-playbook -i "$work/foundry-only-inv.yml" "$work/foundry-only-host.yml" \
  -e "bastion_stack=it" -e "bastion_environment=ansible" -e "bastion_target=vm-it") >"$work/foundry-only.log" 2>&1 \
  || { tail -30 "$work/foundry-only.log" >&2; die "Foundry-only ferrum_host beside kept Edge data failed"; }
in_target test -f /var/lib/ferrum/.bastion-kept.json || die "Foundry-only deploy deleted Edge's kept-data marker!"
in_target python3 -c '
import json
r = json.load(open("/etc/ferrum/bastion.json"))
assert r.get("dataDirs") == {} and r.get("dataDirBindings") == {}, r
' || die "Foundry-only deploy recorded unrelated dataDirs"
in_target rm -rf /etc/ferrum
record "Foundry-only ferrum_host deploy leaves retained Edge .bastion-kept.json marker intact" pass "1.0"

# 7d. Data kept by a removal is deleted by a later remove.yml with bastion_remove_data=true (the
# CLI's destroy --delete-data after a destroy that kept data), although the record is gone: only
# through this stack's marker. Another stack's marker is refused before any change; a removal
# without bastion_remove_data changes nothing.
set_kept_stack() { # set_kept_stack <stack>: rewrite the stack named by the kept-data marker
  in_target python3 -c '
import json, sys
p = "/var/lib/ferrum/.bastion-kept.json"
m = json.load(open(p))
m["stack"] = sys.argv[1]
open(p, "w").write(json.dumps(m, indent=2, sort_keys=True) + "\n")
' "$1"
}
set_kept_stack other-stack
play remove-data-foreign fail remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
grep -q 'Refusing to remove anything' "$work/remove-data-foreign.log" || die "another stack's kept data was not refused"
grep -q 'PLAY \[Remove Ferrum' "$work/remove-data-foreign.log" && die "remove.yml went on to remove another stack's kept data"
in_target test -d /var/lib/ferrum || die "remove.yml deleted another stack's kept data"
set_kept_stack it
record "remove.yml -e bastion_remove_data=true refuses data another stack's removal kept (data kept)" pass "$play_seconds"
play remove-3 0 remove.yml -e bastion_remove_confirm=ansible
[[ "$play_changed" == "0" ]] || die "a removal without bastion_remove_data changed=$play_changed on a host with only kept data"
in_target test -f /var/lib/ferrum/.bastion-kept.json || die "a removal without bastion_remove_data touched the kept data"
record "remove.yml again without bastion_remove_data on a host with only kept data (changed=0)" pass "$play_seconds"
# Round-55 Sol F4: data deletion must refuse nested mount points / bind mounts without deleting
# anything inside the mounted external directory!
in_target sh -c 'mkdir -p /tmp/bastion-ext-backup /var/lib/ferrum/nested-mount && printf "SAFE-EXTERNAL\n" > /tmp/bastion-ext-backup/keep.txt && mount --bind /tmp/bastion-ext-backup /var/lib/ferrum/nested-mount'
play remove-data-nested-mount fail remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
grep -q 'nested mount' "$work/remove-data-nested-mount.log" || die "remove.yml did not refuse nested bind mount inside data dir"
[[ "$(in_target cat /tmp/bastion-ext-backup/keep.txt)" == "SAFE-EXTERNAL" ]] || die "remove.yml deleted/corrupted external bind-mounted data!"
in_target test -f /var/lib/ferrum/.bastion-id || die "remove.yml deleted .bastion-id before mount refusal!"
in_target test -f /var/lib/ferrum/.bastion-kept.json || die "remove.yml deleted .bastion-kept.json before mount refusal!"
in_target sh -c 'umount /var/lib/ferrum/nested-mount && rmdir /var/lib/ferrum/nested-mount && rm -rf /tmp/bastion-ext-backup'
record "remove.yml -e bastion_remove_data=true refuses nested bind mount (external data untouched)" pass "$play_seconds"
# Round-56 Sol F10: if the data root itself is a mountpoint, remove.yml must refuse BEFORE deleting
# .bastion-id or any contents inside the mounted volume.
in_target sh -c 'mkdir -p /tmp/bastion-direct-vol && cp -a /var/lib/ferrum/. /tmp/bastion-direct-vol/ && printf "KEEP-DIRECT\n" > /tmp/bastion-direct-vol/keep.txt && mount --bind /tmp/bastion-direct-vol /var/lib/ferrum'
play remove-data-direct-mount fail remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
grep -q 'itself a mountpoint' "$work/remove-data-direct-mount.log" || die "remove.yml did not refuse directly-mounted data root"
[[ "$(in_target cat /tmp/bastion-direct-vol/keep.txt)" == "KEEP-DIRECT" ]] || die "remove.yml wiped directly-mounted volume before failing!"
in_target test -f /tmp/bastion-direct-vol/.bastion-id || die "remove.yml deleted .bastion-id inside directly-mounted volume!"
in_target sh -c 'umount /var/lib/ferrum && rm -rf /tmp/bastion-direct-vol'
record "remove.yml -e bastion_remove_data=true refuses directly-mounted data root without wiping contents" pass "$play_seconds"
# Round-59 Sol F5 (live leftover .tmp staging file recovery): a half-written regular
# .bastion-deleting-edge.json.tmp beside valid kept data is cleanly recovered and purged.
in_target sh -c 'mkdir -p /etc/ferrum && printf "{\"partial\":\n" > /etc/ferrum/.bastion-deleting-edge.json.tmp'
play remove-data 0 remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
in_target test ! -e /var/lib/ferrum || die "remove.yml -e bastion_remove_data=true left the kept data"
in_target test ! -e /etc/ferrum || die "remove.yml -e bastion_remove_data=true left leftover .bastion-deleting-edge.json.tmp or /etc/ferrum"
in_target id ferrum >/dev/null 2>&1 && die "remove.yml -e bastion_remove_data=true left the ferrum user"
record "remove.yml -e bastion_remove_data=true after a removal that kept data (recovers leftover .tmp receipt, /var/lib/ferrum and ferrum user gone)" \
  "pass (changed=$play_changed)" "$play_seconds"
# Round-58/59 Sol F5 & F6 (live recordless receipt recovery): simulate crash after proof unlink and
# before rmdir (empty dir + durable .bastion-deleting-edge.json with parent_dev/parent_ino), verify
# remove.yml finishes cleanly.
in_target mkdir -p /etc/ferrum /var/lib/ferrum
in_target python3 -c '
import json, os
st = os.stat("/var/lib/ferrum")
ps = os.stat("/var/lib")
receipt = {
    "apiVersion": "bastion.ferrumedge.com/v1alpha1",
    "kind": "DeletingData",
    "managedBy": "ferrum-bastion",
    "stack": "it",
    "environment": "ansible",
    "target": "vm-it",
    "product": "edge",
    "configured": "/var/lib/ferrum",
    "realpath": "/var/lib/ferrum",
    "dev": st.st_dev,
    "ino": st.st_ino,
    "parent_dev": ps.st_dev,
    "parent_ino": ps.st_ino,
}
open("/etc/ferrum/.bastion-deleting-edge.json", "w").write(json.dumps(receipt, indent=2) + "\n")
'
play remove-data-deleting-receipt 0 remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
in_target test ! -e /var/lib/ferrum || die "recordless deleting receipt retry left /var/lib/ferrum"
in_target test ! -e /etc/ferrum || die "recordless deleting receipt retry left /etc/ferrum"
record "remove.yml -e bastion_remove_data=true resumes interrupted recordless deletion receipt cleanly" pass "$play_seconds"
play remove-data-again 0 remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
[[ "$play_changed" == "0" ]] || die "a repeated removal changed=$play_changed on a host with nothing left"
record "remove.yml -e bastion_remove_data=true repeated on a host with nothing left (changed=0)" pass "$play_seconds"

# 7e. A ferrum account another installer created (issue #31): the edge-cloud-init module's installer
# allocates system IDs when 65532 is taken. site.yml and upgrade.yml keep those IDs (upgrade.yml
# under the running Edge, where renumbering failed half way), and Edge restarts with its files readable.
in_target sh -c 'groupadd --system ferrum && useradd --system --gid ferrum --home-dir /var/lib/ferrum --no-create-home --shell /usr/sbin/nologin ferrum'
ids_before=$(in_target id -u ferrum):$(in_target id -g ferrum)
[[ "$ids_before" != "65532:65532" ]] || die "the system account test needs IDs other than 65532 (got $ids_before)"
play account-site 0 site.yml -e "ferrum_edge_config_src=$work/resources.valid.yaml"
[[ "$(in_target id -u ferrum):$(in_target id -g ferrum)" == "$ids_before" ]] || die "site.yml renumbered the existing ferrum account"
[[ "$(in_target stat -c %g /etc/ferrum/ferrum-edge.env)" == "${ids_before#*:}" ]] || die "env file not owned by the existing ferrum group"
pid_before=$(in_target systemctl show -p MainPID --value ferrum-edge.service)
play account-upgrade 0 upgrade.yml -e "ferrum_edge_config_src=$work/resources.valid.yaml"
[[ "$(in_target id -u ferrum):$(in_target id -g ferrum)" == "$ids_before" ]] || die "upgrade.yml renumbered the existing ferrum account"
[[ "$(in_target systemctl show -p MainPID --value ferrum-edge.service)" == "$pid_before" ]] || die "upgrade.yml at the same version restarted Edge"
# The container method runs as ferrum_edge_uid:gid (65532): both playbooks refuse this account in
# their preflight, before ferrum_host, the container runtime or any product role changes the host.
record_before=$(in_target sha256sum /etc/ferrum/bastion.json)
container_args=(-e ferrum_edge_install_method=container
  -e "ferrum_edge_image=docker.io/ferrumedge/ferrum-edge@sha256:$(printf '0%.0s' {1..64})")
for pb in site upgrade; do
  play "account-container-$pb" fail "$pb.yml" "${container_args[@]}"
  grep -q 'Bastion does not renumber an existing service account' "$work/account-container-$pb.log" \
    || die "$pb.yml did not refuse the container method on an account with other IDs"
  # upgrade.yml's first play reads the record through ferrum_host (verify.yml), read-only.
  changers='ferrum_container_runtime|ferrum_edge : Create'
  [[ "$pb" == site ]] && changers="ferrum_host|$changers"
  grep -qE "TASK \[($changers)" "$work/account-container-$pb.log" \
    && die "$pb.yml changed the host before refusing the container account"
  [[ "$(in_target sha256sum /etc/ferrum/bastion.json)" == "$record_before" ]] || die "$pb.yml rewrote bastion.json before refusing"
  [[ "$(in_target id -u ferrum):$(in_target id -g ferrum)" == "$ids_before" ]] || die "$pb.yml renumbered the account"
  [[ "$(in_target systemctl show -p MainPID --value ferrum-edge.service)" == "$pid_before" ]] || die "$pb.yml restarted Edge"
done
in_target systemctl restart ferrum-edge.service
code=""
for _ in $(seq 1 40); do
  code=$(http_code http://127.0.0.1:8000/bastion-it)
  [[ "$code" == "502" ]] && break
  sleep 0.5
done
[[ "$code" == "502" ]] || die "Edge did not serve its route after a restart under the existing account (HTTP $code)"
[[ "$(http_code http://127.0.0.1:9000/health)" == "200" ]] || die "/health not 200 after a restart under the existing account"
record "site.yml and upgrade.yml keep an existing ferrum account's system IDs ($ids_before) and refuse the container method on it in their preflight; Edge restarts and serves its route" \
  pass "$play_seconds"

# 7f. First run on a host the edge-cloud-init module installed in file mode (issue #94): Edge serves
# /etc/ferrum/config.yaml and /etc/ferrum/resources.yaml does not exist. A candidate that fails
# `ferrum-edge validate`, a missing ferrum_edge_config_src, or an invalid document already in place
# at /etc/ferrum/resources.yaml stops upgrade.yml before the binary,
# the unit or ferrum-edge.env change, and Edge restarts on its previous configuration. A valid
# candidate then moves the host to the role's path.
wait_for_route() {
  local code=""
  for _ in $(seq 1 40); do
    code=$(http_code http://127.0.0.1:8000/bastion-it)
    [[ "$code" == "502" ]] && break
    sleep 0.5
  done
  [[ "$code" == "502" ]] || die "$1: Edge did not serve its route after a restart (HTTP $code)"
  [[ "$(http_code http://127.0.0.1:9000/health)" == "200" ]] || die "$1: /health not 200 after a restart"
}
in_target mv /etc/ferrum/resources.yaml /etc/ferrum/config.yaml
in_target sed -i 's|^FERRUM_FILE_CONFIG_PATH=.*|FERRUM_FILE_CONFIG_PATH="/etc/ferrum/config.yaml"|' /etc/ferrum/ferrum-edge.env
in_target systemctl restart ferrum-edge.service
wait_for_route "cloud-init file-mode host"
host_files=(/etc/ferrum/ferrum-edge.env /etc/ferrum/ferrum-edge.secrets.env /etc/systemd/system/ferrum-edge.service
  /usr/local/bin/ferrum-edge /etc/ferrum/config.yaml)
files_before=$(in_target sha256sum "${host_files[@]}")
# prestaged: the same invalid document already sits at /etc/ferrum/resources.yaml (root:ferrum 0640),
# so the install would change nothing and run no validation; the candidate's validation refuses it.
for bad in invalid missing prestaged; do
  src="$work/resources.invalid.yaml"
  [[ "$bad" == missing ]] && src="$work/resources.absent.yaml"
  if [[ "$bad" == prestaged ]]; then
    docker cp "$work/resources.invalid.yaml" "$container:/etc/ferrum/resources.yaml"
    in_target chown root:ferrum /etc/ferrum/resources.yaml
    in_target chmod 0640 /etc/ferrum/resources.yaml
  fi
  play "cloud-init-$bad" fail upgrade.yml -e "ferrum_edge_config_src=$src"
  # The run stops in the validation of the candidate: a missing src at its private copy, an invalid
  # document (also one already in place, which the install would leave unchanged) at the validation.
  failed_at="Validate the resources document"
  [[ "$bad" == missing ]] && failed_at="Copy the resources document for the validation"
  last_task=$(grep -E '^TASK \[' "$work/cloud-init-$bad.log" | grep -v 'Remove the private file' | tail -1)
  [[ "$last_task" == "TASK [ferrum_edge : $failed_at]"* ]] \
    || die "cloud-init-$bad: upgrade.yml did not stop at '$failed_at' (last task: $last_task)"
  grep -q 'TASK \[ferrum_edge : Remove the private file\]' "$work/cloud-init-$bad.log" \
    || die "cloud-init-$bad: the private validation copy was not removed"
  in_target sh -c 'ls /tmp/ansible.*.resources.yaml 2>/dev/null' && die "cloud-init-$bad: the private validation copy was left in /tmp"
  if [[ "$bad" == prestaged ]]; then
    want_doc=$(python3 -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' \
      "$work/resources.invalid.yaml")
    [[ "$(in_target sha256sum /etc/ferrum/resources.yaml | awk '{print $1}')" == "$want_doc" ]] \
      || die "cloud-init-prestaged: the pre-staged document changed"
    in_target rm /etc/ferrum/resources.yaml
  fi
  grep -qE 'TASK \[ferrum_edge : (Install the verified binary|Install the canonical systemd unit|Write non-secret settings|Write secret settings)' \
    "$work/cloud-init-$bad.log" && die "cloud-init-$bad: the binary, unit or settings were written before the document"
  [[ "$(in_target sha256sum "${host_files[@]}")" == "$files_before" ]] \
    || die "cloud-init-$bad: the settings, unit, binary or served document changed"
  in_target test ! -e /etc/ferrum/resources.yaml || die "cloud-init-$bad: /etc/ferrum/resources.yaml was written"
  in_target systemctl restart ferrum-edge.service
  wait_for_route "cloud-init-$bad"
done
record "first upgrade.yml on a cloud-init file-mode host (/etc/ferrum/config.yaml) with an invalid, missing or pre-staged invalid document: settings, unit and binary unchanged, Edge restarts and serves its route" \
  pass "$play_seconds"
play cloud-init-valid 0 upgrade.yml -e "ferrum_edge_config_src=$work/resources.valid.yaml"
in_target grep -qx 'FERRUM_FILE_CONFIG_PATH="/etc/ferrum/resources.yaml"' /etc/ferrum/ferrum-edge.env \
  || die "cloud-init-valid: ferrum-edge.env does not name /etc/ferrum/resources.yaml"
in_target test -f /etc/ferrum/resources.yaml || die "cloud-init-valid: /etc/ferrum/resources.yaml missing"
wait_for_route "cloud-init-valid"
in_target systemctl restart ferrum-edge.service
wait_for_route "cloud-init-valid (restart)"
in_target rm -f /etc/ferrum/config.yaml
record "upgrade.yml with a valid document then moves the cloud-init host to /etc/ferrum/resources.yaml; Edge restarts and serves its route" \
  "pass (changed=$play_changed)" "$play_seconds"
play account-remove 0 remove.yml -e bastion_remove_confirm=ansible -e bastion_remove_data=true
in_target id ferrum >/dev/null 2>&1 && die "remove.yml -e bastion_remove_data=true left the ferrum user"
in_target sh -c 'if getent group ferrum >/dev/null; then groupdel ferrum; fi'

# 8. Standalone cloud-init user data (no Ansible roles): schema, then write_files + runcmd.
t0=$(now)
docker run --rm -i --network bridge --entrypoint /bin/sh "$image" -c \
  'apt-get update -qq && apt-get install -y -qq --no-install-recommends cloud-init >/dev/null 2>&1 \
   && cat >/tmp/user-data && cloud-init --version && cloud-init schema --config-file /tmp/user-data' \
  <"$repo/vm/cloud-init/ferrum-edge.yaml" >"$work/cloud-init-schema.log" 2>&1 \
  || { cat "$work/cloud-init-schema.log" >&2; die "cloud-init schema"; }
capture "$work/cloud-init-schema.log" "$evidence/cloud-init-schema.log"
record "vm/cloud-init/ferrum-edge.yaml: cloud-init schema ($(grep -m1 -o 'cloud-init [0-9][^ ]*' "$work/cloud-init-schema.log" || echo cloud-init))" \
  pass "$(elapsed "$t0" "$(now)")"
# A secret settings file the operator delivered first; the install script closes it.
in_target sh -ec '
  mkdir -p /etc/ferrum
  printf "# delivered by the operator\n" >/etc/ferrum/ferrum-edge.secrets.env
  chmod 0644 /etc/ferrum/ferrum-edge.secrets.env'
t0=$(now)
(cd "$bundle" && ansible-playbook -i "$work/inventory.yml" "$here/cloud-init-apply.yml" \
  -e "cloud_init_file=$repo/vm/cloud-init/ferrum-edge.yaml") >"$work/cloud-init-apply.log" 2>&1 \
  || { tail -40 "$work/cloud-init-apply.log" >&2; die "cloud-init user data did not apply"; }
[[ "$(in_target stat -c '%a %U %G' /etc/ferrum/ferrum-edge.secrets.env)" == "600 root root" ]] \
  || die "cloud-init: secrets file mode/owner"
capture "$work/cloud-init-apply.log" "$evidence/cloud-init-apply.log"
[[ "$(in_target systemctl is-active ferrum-edge.service)" == "active" ]] || die "cloud-init: ferrum-edge.service not active"
got=$(in_target sha256sum /usr/local/bin/ferrum-edge | awk '{print $1}')
[[ "$got" == "$want" ]] || die "cloud-init: installed binary sha256 $got != catalog $want"
[[ "$(http_code http://127.0.0.1:9000/health)" == "200" ]] || die "cloud-init: /health not 200"
record "vm/cloud-init/ferrum-edge.yaml applied (write_files + runcmd): sha256 verified, unit active, /health 200" \
  pass "$(elapsed "$t0" "$(now)")"

status="PASS"
