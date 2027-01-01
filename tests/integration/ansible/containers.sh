#!/usr/bin/env bash
# Integration test for the Ansible roles that run a product from a container image: ferrum_foundry,
# ferrum_nexus and ferrum_edge with ferrum_edge_install_method=container. run.sh covers the rest of
# the bundle. CI runs it (make test-ansible-containers, job `ansible-containers`).
#
# THE TARGET IS THE MACHINE THIS RUNS ON: the playbooks install units, accounts and files with sudo
# and use its Docker daemon. So it refuses to run, before it changes anything, unless GitHub Actions
# says that this is one of its disposable hosted runners.
#
# For each product: the first site.yml, verify.yml and a second site.yml (changed=0). Then a service
# that still runs with earlier settings, and one that still runs an earlier image: verify.yml fails,
# site.yml restarts it, verify.yml passes. Last, remove.yml.
#
# Needs: Ubuntu with systemd, passwordless sudo, Docker with buildx, curl, git, python3 and
# ansible-core >= 2.17.5. Network: Docker Hub, and GitHub for the Nexus build (Nexus publishes no image).
# Scratch and evidence (RESULTS.md and redacted logs): tests/integration/ansible/.work/containers/.
set -euo pipefail

if [[ "${GITHUB_ACTIONS:-}" != "true" || "${RUNNER_ENVIRONMENT:-}" != "github-hosted" ]]; then
  echo "[ansible-containers] refusing to run: this test installs Edge, Foundry and Nexus on the machine it runs on." >&2
  echo "[ansible-containers] It runs only on a disposable GitHub-hosted runner (GITHUB_ACTIONS=true, RUNNER_ENVIRONMENT=github-hosted)." >&2
  exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
# shellcheck source=tests/lib/suite-pins.sh
. "$repo/tests/lib/suite-pins.sh"
bundle="$repo/ansible"
work="$here/.work/containers"
evidence="$work/evidence"
host=it-containers
# Fixtures on loopback: a registry for the images no registry publishes, and Edge's database.
registry=bastion-it-registry
registry_address=127.0.0.1:5000
registry_image=docker.io/library/registry:3.1.2@sha256:82f6ff4a7f982960c8aa51617fea3aabc485df6e55cce80d22deb1de36f1bc3c # resolved 2027-01-01
database=bastion-it-postgres

products=(edge foundry nexus)
declare -A health=(
  [edge]=http://127.0.0.1:9000/health
  [foundry]=http://127.0.0.1:8080/api/health/ready
  [nexus]=http://127.0.0.1:8787/api/health
)
declare -A verify_play=([edge]="Verify Ferrum Edge" [foundry]="Verify Ferrum Foundry" [nexus]="Verify Ferrum Nexus")
# One setting per product that only its env file holds, with the value it starts with and another one.
declare -A setting=([edge]=FERRUM_LOG_LEVEL [foundry]=FERRUM_AUTH_LOGIN_URL [nexus]=NEXUS_LOG_LEVEL)
declare -A first_value=([edge]=warn [foundry]=/oauth2/start [nexus]=info)
declare -A next_value=([edge]=info [foundry]=/oauth2/sign_in [nexus]=warn)
# What the inventory says now (write_inventory), and what ran before a play (snapshot).
declare -A value image pinned earlier pid_before container_before

log() { printf '[ansible-containers] %s\n' "$*" >&2; }
die() { log "FAIL: $*"; exit 1; }
now() { python3 -c 'import time; print(f"{time.time():.3f}")'; }
elapsed() { python3 -c 'import sys; print(f"{float(sys.argv[2]) - float(sys.argv[1]):.1f}")' "$1" "$2"; }

# --- what the host must be (read-only) --------------------------------------------------------
for tool in docker sudo systemctl curl git python3 ansible-playbook timeout; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
[[ -d /run/systemd/system ]] || die "systemd does not run here"
sudo -n true || die "passwordless sudo is required"
systemctl is-active --quiet docker.service || die "docker.service is not active"
docker buildx version >/dev/null || die "docker buildx is required"
for port in 5000 5432 8000 8080 8443 8787 9000; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then die "something already listens on port $port"; fi
done

rm -rf -- "$work"
mkdir -p "$evidence" "$work/group_vars/all" "$work/units"
results=()
fixtures=() # ids of the containers this run created
status=FAIL
record() { results+=("| $1 | $2 | $3 |"); log "$2: $1 ($3 s)"; }

# redact <file> <copy>: a copy without the secret values; exit 3 when the file held one.
redact() {
  python3 -I -c '
import os, sys
data = open(sys.argv[1], encoding="utf-8", errors="replace").read()
found = False
for key, value in os.environ.items():
    if key.startswith("BASTION_SECRET_") and value and value in data:
        found, data = True, data.replace(value, "[REDACTED]")
open(sys.argv[2], "w", encoding="utf-8").write(data)
sys.exit(3 if found else 0)
' "$1" "$2"
}

finish() {
  local rc=$? product
  set +e
  if [[ $rc -ne 0 ]]; then
    for product in "${products[@]}"; do
      {
        systemctl status --no-pager --lines=0 "ferrum-$product.service"
        sudo journalctl -u "ferrum-$product.service" --no-pager -n 200
      } >"$work/journal-$product.log" 2>&1
      redact "$work/journal-$product.log" "$evidence/journal-$product.log"
    done
  fi
  [[ ${#fixtures[@]} -eq 0 ]] || docker rm -f -v "${fixtures[@]}" >/dev/null 2>&1
  {
    printf '# Ansible roles with container services: results\n\n'
    printf 'Overall: **%s** (%s)\n\n' "$status" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    # shellcheck disable=SC1091 # the runner's, not in the repository
    printf -- '- Target: this runner, %s, kernel %s, %s\n' \
      "$(. /etc/os-release && printf '%s' "$PRETTY_NAME")" "$(uname -rm)" "$(systemctl --version | head -1)"
    printf -- '- Suite %s, commit %s\n' "$(suite_current "$repo")" "${GITHUB_SHA:-unknown}"
    printf -- '- Docker: %s\n' "$(docker info --format '{{.ServerVersion}}, storage driver {{.Driver}}')"
    printf -- '- ansible-core: %s\n' "$(ansible-playbook --version | head -1)"
    for product in "${products[@]}"; do
      # shellcheck disable=SC2016 # Markdown
      printf -- '- %s: `%s`\n' "$product" "${pinned[$product]:-not built}"
    done
    printf '\n| Step | Result | Seconds |\n|---|---|---|\n'
    printf '%s\n' ${results[@]+"${results[@]}"}
  } >"$evidence/RESULTS.md"
  log "results: $evidence/RESULTS.md ($status)"
  exit "$rc"
}
trap finish EXIT

# --- secrets ----------------------------------------------------------------------------------
# Throwaway values that reach the playbooks only through the environment, as for a real deploy.
random() { python3 -c 'import secrets; print(secrets.token_hex(32))'; }
BASTION_SECRET_EDGE_ADMIN_JWT=$(random)
BASTION_SECRET_FOUNDRY_TRUSTED_PROXY=$(random)
BASTION_SECRET_NEXUS_SECRET_KEY=$(random)
BASTION_SECRET_NEXUS_BOOTSTRAP_TOKEN=$(random)
BASTION_SECRET_IT_DATABASE_PASSWORD=$(random) # read by no role; the prefix makes redact cover it
BASTION_SECRET_EDGE_DB_URL="postgres://ferrum:$BASTION_SECRET_IT_DATABASE_PASSWORD@127.0.0.1:5432/ferrum?sslmode=disable"
export BASTION_SECRET_EDGE_ADMIN_JWT BASTION_SECRET_EDGE_DB_URL BASTION_SECRET_FOUNDRY_TRUSTED_PROXY \
  BASTION_SECRET_NEXUS_SECRET_KEY BASTION_SECRET_NEXUS_BOOTSTRAP_TOKEN BASTION_SECRET_IT_DATABASE_PASSWORD

# --- fixtures and images ----------------------------------------------------------------------
t0=$(now)
# start_fixture <docker create arguments>: `create` prints the id also when the start then fails.
start_fixture() {
  local id
  id=$(docker create --quiet "$@")
  fixtures+=("$id")
  docker start "$id" >/dev/null
}
start_fixture --name "$registry" --publish "$registry_address:5000" "$registry_image"
postgres_image=$(suite_third_party_image "$repo" postgres)
POSTGRES_PASSWORD="$BASTION_SECRET_IT_DATABASE_PASSWORD" start_fixture --name "$database" \
  --publish 127.0.0.1:5432:5432 --env POSTGRES_PASSWORD --env POSTGRES_USER=ferrum --env POSTGRES_DB=ferrum \
  "$postgres_image"
# Over TCP: while the image creates the database, the server listens on its socket only.
for _ in $(seq 1 60); do
  if docker exec "$database" pg_isready --quiet --host 127.0.0.1 --username ferrum \
    && curl --silent --fail --output /dev/null "http://$registry_address/v2/"; then fixtures_ready=true; break; fi
  sleep 1
done
[[ "${fixtures_ready:-}" == true ]] || die "the registry or the database did not start"
record "Fixtures: a registry, and PostgreSQL for Edge, on loopback" pass "$(elapsed "$t0" "$(now)")"

t0=$(now)
edge_digest=$(suite_image_digest "$repo" edge)
foundry_digest=$(suite_image_digest "$repo" foundry)
nexus_commit=$(suite_commit "$repo" nexus)
pinned[edge]="docker.io/ferrumedge/ferrum-edge@$edge_digest"
pinned[foundry]="docker.io/ferrumedge/ferrum-foundry@$foundry_digest"
"$repo/scripts/build-nexus-image.sh" --commit "$nexus_commit" --tag ferrum-bastion/nexus:it \
  --push "$registry_address/ferrum-bastion/nexus" >"$work/nexus.json" 2>"$work/nexus-build.log" \
  || { tail -40 "$work/nexus-build.log" >&2; die "the Nexus image did not build"; }
pinned[nexus]=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["reference"])' "$work/nexus.json")
# Depending on its image store, Docker keeps what it pushed. The role must pull it.
docker image rm "$registry_address/ferrum-bastion/nexus:it" >/dev/null 2>&1 || true
record "Nexus image built from the commit the suite pins (scripts/build-nexus-image.sh --push)" pass "$(elapsed "$t0" "$(now)")"

# --- inventory and plays ----------------------------------------------------------------------
cat >"$work/inventory.yml" <<EOF
all:
  children:
    ferrum_edge:
      hosts:
        $host:
          ansible_connection: local
          ansible_python_interpreter: /usr/bin/python3
      children:
        ferrum_cp:
        ferrum_dp:
    ferrum_foundry:
      hosts:
        $host:
    ferrum_nexus:
      hosts:
        $host:
EOF
write_inventory() { # the group variables from value[] and image[]
  cat >"$work/group_vars/all/bastion.yml" <<EOF
bastion_stack: it
bastion_environment: containers
bastion_target: vm-it
# The runner keeps the Docker and the time synchronization it came with.
ferrum_container_runtime_install: false
ferrum_host_time_sync: false
ferrum_edge_install_method: container
ferrum_edge_image: ${image[edge]}
# Nexus writes to Edge's admin API, which is read-only in file mode.
ferrum_edge_mode: database
ferrum_edge_env:
  FERRUM_DB_TYPE: postgres
  FERRUM_BACKEND_ALLOW_IPS: public
  FERRUM_LOG_LEVEL: ${value[edge]}
ferrum_foundry_image: ${image[foundry]}
ferrum_foundry_env:
  FERRUM_AUTH_LOGIN_URL: ${value[foundry]}
ferrum_nexus_image: ${image[nexus]}
ferrum_nexus_public_url: https://portal.example.com
ferrum_nexus_env:
  NEXUS_LOG_LEVEL: ${value[nexus]}
EOF
}

export ANSIBLE_NOCOLOR=1 ANSIBLE_FORCE_COLOR=0 ANSIBLE_RETRY_FILES_ENABLED=0 ANSIBLE_PIPELINING=1
# play <log name> <pass|fail> <playbook> [args...]; sets play_changed and play_seconds.
play() {
  local name=$1 expect=$2 playbook=$3 start rc=0 leak=0
  shift 3
  start=$(now)
  (cd "$bundle" && timeout --kill-after=30 900 ansible-playbook -i "$work/inventory.yml" "playbooks/$playbook" "$@") \
    >"$work/$name.log" 2>&1 || rc=$?
  play_seconds=$(elapsed "$start" "$(now)")
  redact "$work/$name.log" "$evidence/$name.log" || leak=$?
  [[ $leak -eq 0 ]] || die "$name: a secret value appeared in Ansible's output"
  if [[ "$expect" == pass && $rc -ne 0 ]] || [[ "$expect" == fail && $rc -eq 0 ]]; then
    tail -40 "$evidence/$name.log" >&2
    die "$name: $playbook ended with $rc, expected to $expect"
  fi
  play_changed=$(sed -nE "s/^${host}[[:space:]]*:.*changed=([0-9]+).*/\1/p" "$work/$name.log")
  [[ "$play_changed" =~ ^[0-9]+$ ]] || die "$name: no recap for $host"
}
last_play() { sed -nE 's/^PLAY \[(.*)\] \**$/\1/p' "$work/$1.log" | tail -1; }

# --- what runs --------------------------------------------------------------------------------
unit_pid() { systemctl show --property=MainPID --value "ferrum-$1.service"; }
container_id() { docker container inspect --format '{{.Id}}' "ferrum-$1" 2>/dev/null || true; }
running_image() { docker container inspect --format '{{.Config.Image}}' "ferrum-$1"; }
# Only the one setting leaves this pipe: a container's environment also holds its secrets.
running_value() {
  docker container inspect --format '{{range .Config.Env}}{{println .}}{{end}}' "ferrum-$1" | sed -n "s|^${setting[$1]}=||p"
}
wait_healthy() {
  for _ in $(seq 1 120); do
    if systemctl is-active --quiet "ferrum-$1.service" \
      && curl --silent --fail --max-time 5 --output /dev/null "${health[$1]}"; then return 0; fi
    sleep 1
  done
  die "$1 did not become healthy"
}
runs() { # runs <product> <image> <value>: it is healthy and runs with this image and this setting
  wait_healthy "$1"
  [[ "$(running_image "$1")" == "$2" ]] || die "$1 runs $(running_image "$1"), expected $2"
  [[ "$(running_value "$1")" == "$3" ]] || die "$1 runs with ${setting[$1]}=$(running_value "$1"), expected $3"
}
snapshot() {
  local product
  for product in "${products[@]}"; do
    pid_before[$product]=$(unit_pid "$product")
    container_before[$product]=$(container_id "$product")
  done
}
kept() { # kept <log name> <product...>: these were not restarted since the snapshot
  local name=$1 product
  shift
  for product in "$@"; do
    [[ "$(unit_pid "$product")" == "${pid_before[$product]}" && "$(container_id "$product")" == "${container_before[$product]}" ]] \
      || die "$name: $product was restarted"
  done
}
restarted() { # restarted <log name> <product>: a new process and a new container since the snapshot
  [[ "$(unit_pid "$2")" != 0 && "$(unit_pid "$2")" != "${pid_before[$2]}" ]] || die "$1: $2 has no new main process"
  [[ -n "$(container_id "$2")" && "$(container_id "$2")" != "${container_before[$2]}" ]] || die "$1: $2 has no new container"
}
others() { local product; for product in "${products[@]}"; do [[ "$product" == "$1" ]] || printf '%s\n' "$product"; done; }
# What the role installs for a product: content, inode and time, so that the same content written again shows
# up too. Checksums of secrets, so never printed.
installed_files() {
  local files=("/etc/systemd/system/ferrum-$1.service" "/etc/ferrum/ferrum-$1.env" "/etc/ferrum/ferrum-$1.secrets.env")
  sudo sha256sum "${files[@]}" && sudo stat -c '%n %i %Y %Z' "${files[@]}"
}
# reported <log name> <text>: the play printed it. Ansible wraps a long message over several lines.
reported() { tr -s '[:space:]' ' ' <"$work/$1.log" | grep -F -- "$2" >/dev/null; }
# outdated <log name> <product> <settings|image>: the play said that this service is outdated, and why.
outdated() {
  local reason="/etc/ferrum/ferrum-$2.env "
  [[ "$3" == settings ]] || reason="it runs another image than ${image[$2]}"
  reported "$1" "ferrum-$2.service is outdated: " || die "$1: it did not say that $2 is outdated"
  reported "$1" "$reason" || die "$1: it did not name the outdated $3 of $2"
}
nexus_reaches_edge() {
  for _ in $(seq 1 60); do
    if curl --silent --max-time 5 http://127.0.0.1:8787/api/health/edge \
      | python3 -c 'import json, sys; sys.exit(json.load(sys.stdin).get("status") != "ok")' 2>/dev/null; then return 0; fi
    sleep 1
  done
  die "Nexus does not reach Edge"
}

# --- an outdated service ----------------------------------------------------------------------
# cut_off <product> <log name>: a site.yml that ends between the installation of what the inventory
# now says and the restart. systemd refuses the restart, so the role fails there, and the service
# goes on with what it was started with.
cut_off() {
  local dropin="/run/systemd/system/ferrum-$1.service.d"
  sudo mkdir -p "$dropin"
  printf '[Unit]\nRefuseManualStop=yes\n' | sudo tee "$dropin/bastion-it.conf" >/dev/null
  snapshot
  play "$2" fail site.yml
  reported "$2" "Operation refused, unit ferrum-$1.service" || die "$2: site.yml did not end at the restart of $1"
  kept "$2" "${products[@]}"
  sudo rm -r "$dropin"
  sudo systemctl daemon-reload
}
# refused <product> <log name> <settings|image>: verify.yml fails on this product for this reason, and changes
# nothing.
refused() {
  wait_healthy "$1"
  snapshot
  play "$2" fail verify.yml
  [[ "$(last_play "$2")" == "${verify_play[$1]}" ]] || die "$2: verify.yml failed in '$(last_play "$2")', not on $1"
  outdated "$2" "$1" "$3"
  [[ "$play_changed" == 0 ]] || die "$2: verify.yml changed=$play_changed"
  kept "$2" "${products[@]}"
}
# repaired <product> <log name> <settings|image>: the next site.yml has no file to install, and still restarts
# this product, for this reason, and no other. Then verify.yml passes.
repaired() {
  local files other
  mapfile -t other < <(others "$1")
  files=$(installed_files "$1")
  snapshot
  play "$2" pass site.yml
  outdated "$2" "$1" "$3"
  [[ "$play_changed" != 0 ]] || die "$2: site.yml reported changed=0"
  [[ "$(installed_files "$1")" == "$files" ]] || die "$2: site.yml wrote the installed files of $1"
  restarted "$2" "$1"
  kept "$2" "${other[@]}"
  runs "$1" "${image[$1]}" "${value[$1]}"
  play "$2-verify" pass verify.yml
  [[ "$play_changed" == 0 ]] || die "$2-verify: verify.yml changed=$play_changed"
}

# 1. First converge, second converge, verification.
for product in "${products[@]}"; do
  image[$product]=${pinned[$product]}
  value[$product]=${first_value[$product]}
done
write_inventory
t0=$(now)
play site-first pass site.yml
for product in "${products[@]}"; do
  runs "$product" "${pinned[$product]}" "${first_value[$product]}"
  [[ "$(systemctl is-enabled "ferrum-$product.service")" == enabled ]] || die "ferrum-$product.service is not enabled"
  [[ "$(sudo stat -c '%a %U %G' "/etc/ferrum/ferrum-$product.secrets.env")" == "600 root root" ]] \
    || die "ferrum-$product.secrets.env: mode or owner"
done
nexus_image_is_commit "${pinned[nexus]}" "$nexus_commit" || die "Nexus does not run the commit the suite pins"
nexus_reaches_edge
record "First site.yml: Edge (container method, database mode), Foundry and Nexus are healthy on the pinned images, and Nexus reaches Edge" \
  pass "$(elapsed "$t0" "$(now)")"
play verify-first pass verify.yml
[[ "$play_changed" == 0 ]] || die "verify-first: verify.yml changed=$play_changed"
record "verify.yml" "pass (changed=0)" "$play_seconds"
snapshot
play site-second pass site.yml
[[ "$play_changed" == 0 ]] || die "site-second: site.yml changed=$play_changed"
kept site-second "${products[@]}"
record "Second site.yml" "pass (changed=0)" "$play_seconds"

# 2. A service that still runs with earlier settings.
for product in "${products[@]}"; do
  t0=$(now)
  value[$product]=${next_value[$product]}
  write_inventory
  cut_off "$product" "$product-settings-cut-off"
  sudo grep -qxF "${setting[$product]}=\"${value[$product]}\"" "/etc/ferrum/ferrum-$product.env" \
    || die "$product: the new setting is not installed"
  runs "$product" "${image[$product]}" "${first_value[$product]}"
  refused "$product" "$product-settings-verify" settings
  repaired "$product" "$product-settings-site" settings
  record "$product left on earlier settings: refused by verify.yml, restarted by site.yml, then accepted by verify.yml" \
    pass "$(elapsed "$t0" "$(now)")"
done

# 3. A service that still runs an earlier image. The earlier image is the pinned one with a label: another
# image that runs the same program, so the way back needs no migration.
t0=$(now)
for product in "${products[@]}"; do
  printf 'FROM %s\nLABEL com.ferrumedge.bastion.test=earlier\n' "${pinned[$product]}" \
    | docker buildx build --quiet --push --tag "$registry_address/earlier/$product:it" --metadata-file "$work/earlier.json" - \
      >"$work/earlier-$product.log" 2>&1 || { cat "$work/earlier-$product.log" >&2; die "the earlier $product image did not build"; }
  earlier[$product]="$registry_address/earlier/$product@$(
    python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["containerimage.digest"])' "$work/earlier.json"
  )"
  image[$product]=${earlier[$product]}
done
write_inventory
play site-earlier-images pass site.yml
for product in "${products[@]}"; do
  runs "$product" "${earlier[$product]}" "${value[$product]}"
  cp "/etc/systemd/system/ferrum-$product.service" "$work/units/"
done
record "site.yml moves the three services to another image" "pass (changed=$play_changed)" "$(elapsed "$t0" "$(now)")"

for product in "${products[@]}"; do
  t0=$(now)
  unit="/etc/systemd/system/ferrum-$product.service"
  image[$product]=${pinned[$product]}
  write_inventory
  cut_off "$product" "$product-image-cut-off"
  sudo grep -qF "${pinned[$product]}" "$unit" || die "$product: the unit does not name the pinned image"
  runs "$product" "${earlier[$product]}" "${value[$product]}"
  refused "$product" "$product-image-verify" image
  # The container ends by itself while systemd still has the earlier unit loaded, and systemd starts the
  # earlier image again. The process is now newer than every installed file.
  sudo cp -p "$unit" "$work/units/installed"
  sudo cp "$work/units/ferrum-$product.service" "$unit"
  sudo systemctl daemon-reload
  sudo mv -f "$work/units/installed" "$unit"
  snapshot
  docker kill "ferrum-$product" >/dev/null
  for _ in $(seq 1 60); do
    [[ "$(unit_pid "$product")" =~ ^(0|${pid_before[$product]})$ ]] || break
    sleep 1
  done
  wait_healthy "$product"
  restarted "$product-image-restart" "$product"
  runs "$product" "${earlier[$product]}" "${value[$product]}"
  refused "$product" "$product-image-verify-restarted" image
  repaired "$product" "$product-image-site" image
  record "$product left on an earlier image, also started again by systemd: refused by verify.yml, restarted by site.yml, then accepted by verify.yml" \
    pass "$(elapsed "$t0" "$(now)")"
done
nexus_reaches_edge
snapshot
play site-last pass site.yml
[[ "$play_changed" == 0 ]] || die "site-last: site.yml changed=$play_changed"
kept site-last "${products[@]}"
record "site.yml after all of it; Nexus reaches Edge" "pass (changed=0)" "$play_seconds"

# 4. Removal.
play remove pass remove.yml -e bastion_remove_confirm=containers -e bastion_remove_data=true
for product in "${products[@]}"; do
  [[ "$(systemctl show --property=LoadState --value "ferrum-$product.service")" == not-found ]] || die "remove.yml left ferrum-$product.service"
  [[ "$(unit_pid "$product")" == 0 ]] || die "ferrum-$product.service still has a process"
  left=$(docker ps --all --quiet --filter "name=^/ferrum-$product\$")
  [[ -z "$left" ]] || die "remove.yml left the container ferrum-$product"
  if curl --silent --max-time 5 --output /dev/null "${health[$product]}"; then die "$product still answers after remove.yml"; fi
done
for path in /etc/ferrum/bastion.json /etc/ferrum/ferrum-{edge,foundry,nexus}{,.secrets}.env /var/lib/ferrum /var/lib/ferrum-nexus; do
  sudo test ! -e "$path" || die "remove.yml left $path"
done
record "remove.yml -e bastion_remove_data=true: services, containers, settings, data and the ownership record are gone" \
  "pass (changed=$play_changed)" "$play_seconds"

status=PASS
