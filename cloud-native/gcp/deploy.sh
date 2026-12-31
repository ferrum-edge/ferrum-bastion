#!/usr/bin/env bash
# Ferrum Edge on a single Compute Engine VM with gcloud (experimental).
#
# DRY RUN BY DEFAULT: prints every gcloud command it would run. Nothing is created unless
# --execute is given. Run render.sh first to produce the user-data file.
#
# Creates, in an EXISTING VPC/subnetwork:
#   - a dedicated service account, granted roles/secretmanager.secretAccessor on each --secret
#     only (Edge resolves <NAME>_GCP natively with it; upstream FEATURES.md, Secrets Management)
#   - firewall rules targeting that service account: proxy TCP 80/443 (+ UDP 443 with --http3)
#     from --proxy-cidr, and an explicit deny for the admin ports 9000/9443 and SSH
#   - an Ubuntu 24.04 Shielded VM without an external IP (unless --public-ip), OS Login on,
#     project-wide SSH keys blocked, serial port off, user-data from render.sh
#
# Usage:
#   deploy.sh --project P --zone Z --name N --network NET --subnet SUBNET \
#             --proxy-cidr CIDR [--proxy-cidr CIDR ...] --user-data FILE \
#             [--secret projects/P/secrets/S ...] [--http3] [--public-ip] \
#             [--machine-type e2-standard-2] [--stack S --environment E] [--execute]
set -euo pipefail

usage() { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; }
fail() { printf 'deploy.sh: %s\n' "$*" >&2; exit 2; }

project="" zone="" name="" network="" subnet="" user_data="" machine_type="e2-standard-2"
stack="" environment="" http3=false public_ip=false execute=false
proxy_cidrs=() secrets=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --project) project="${2:?}"; shift 2 ;;
    --zone) zone="${2:?}"; shift 2 ;;
    --name) name="${2:?}"; shift 2 ;;
    --network) network="${2:?}"; shift 2 ;;
    --subnet) subnet="${2:?}"; shift 2 ;;
    --proxy-cidr) proxy_cidrs+=("${2:?}"); shift 2 ;;
    --secret) secrets+=("${2:?}"); shift 2 ;;
    --user-data) user_data="${2:?}"; shift 2 ;;
    --machine-type) machine_type="${2:?}"; shift 2 ;;
    --stack) stack="${2:?}"; shift 2 ;;
    --environment) environment="${2:?}"; shift 2 ;;
    --http3) http3=true; shift ;;
    --public-ip) public_ip=true; shift ;;
    --execute) execute=true; shift ;;
    -h | --help) usage; exit 0 ;;
    *) fail "unknown argument: $1 (see --help)" ;;
  esac
done

for required in project zone name network subnet user_data; do
  [[ -n "${!required}" ]] || fail "--${required//_/-} is required"
done
[[ ${#proxy_cidrs[@]} -gt 0 ]] || fail "--proxy-cidr is required (use 0.0.0.0/0 deliberately for a public gateway)"
[[ "$name" =~ ^[a-z]([a-z0-9-]{0,22}[a-z0-9])?$ ]] || fail "--name must be 1-24 lowercase letters, digits or hyphens, starting with a letter"
[[ "$zone" =~ ^[a-z]+-[a-z]+[0-9]+-[a-z]$ ]] || fail "--zone looks invalid: $zone"
[[ -f "$user_data" ]] || fail "--user-data $user_data not found (run render.sh)"
head -1 "$user_data" | grep -qx '#cloud-config' || fail "--user-data is not a cloud-config document"
for cidr in "${proxy_cidrs[@]}"; do
  [[ "$cidr" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}/[0-9]{1,2}$ ]] || fail "invalid --proxy-cidr: $cidr"
done
for secret in ${secrets[@]+"${secrets[@]}"}; do
  [[ "$secret" =~ ^projects/[^/]+/secrets/[A-Za-z0-9_-]+$ ]] || fail "--secret must be projects/<p>/secrets/<s>: $secret"
done
# render.sh prints the --secret arguments matching the user-data's _GCP references. A reference
# without a grant makes Edge fail at startup (fail closed), not run without the secret.
region="${zone%-*}"
sa_email="${name}-edge@${project}.iam.gserviceaccount.com"
labels="managed-by=ferrum-bastion"
[[ -n "$stack" ]] && labels+=",bastion-stack=${stack}"
[[ -n "$environment" ]] && labels+=",bastion-environment=${environment}"
proxy_ranges="$(IFS=,; printf '%s' "${proxy_cidrs[*]}")"

run() {
  printf '+'
  printf ' %q' "$@"
  printf '\n'
  if $execute; then
    "$@"
  fi
}

if $execute; then
  command -v gcloud >/dev/null 2>&1 || fail "gcloud is required with --execute"
  printf 'deploy.sh: EXECUTING in project %s (zone %s)\n' "$project" "$zone" >&2
else
  printf 'deploy.sh: dry run (nothing is created); add --execute to run these commands\n' >&2
fi

# 1. Identity: a dedicated service account with access to the declared secrets only.
run gcloud iam service-accounts create "${name}-edge" --project "$project" \
  --display-name "Ferrum Edge ${name}" \
  --description "Ferrum Bastion: reads only the Secret Manager secrets declared for this VM."
for secret in ${secrets[@]+"${secrets[@]}"}; do
  secret_project="$(cut -d/ -f2 <<<"$secret")"
  secret_id="$(cut -d/ -f4 <<<"$secret")"
  run gcloud secrets add-iam-policy-binding "$secret_id" --project "$secret_project" \
    --member "serviceAccount:${sa_email}" --role roles/secretmanager.secretAccessor --condition=None
done

# 2. Firewall: proxy ports only; explicit deny for admin and SSH (beats default-allow rules).
allow="tcp:80,tcp:443"
$http3 && allow+=",udp:443"
run gcloud compute firewall-rules create "${name}-edge-proxy" --project "$project" \
  --network "$network" --direction INGRESS --priority 900 --action ALLOW --rules "$allow" \
  --source-ranges "$proxy_ranges" --target-service-accounts "$sa_email" \
  --enable-logging --logging-metadata include-all
run gcloud compute firewall-rules create "${name}-edge-deny-admin-ssh" --project "$project" \
  --network "$network" --direction INGRESS --priority 1000 --action DENY \
  --rules tcp:9000,tcp:9443,tcp:22 --source-ranges 0.0.0.0/0 \
  --target-service-accounts "$sa_email" --enable-logging --logging-metadata include-all

# 3. Optional static external IP.
address_args=(--no-address)
if $public_ip; then
  run gcloud compute addresses create "${name}-edge" --project "$project" --region "$region"
  address_args=(--address "${name}-edge")
fi

# 4. The VM.
run gcloud compute instances create "${name}-edge" --project "$project" --zone "$zone" \
  --machine-type "$machine_type" --subnet "$subnet" "${address_args[@]}" \
  --image-family ubuntu-2404-lts-amd64 --image-project ubuntu-os-cloud \
  --boot-disk-type pd-balanced --boot-disk-size 20GB \
  --service-account "$sa_email" --scopes cloud-platform \
  --shielded-secure-boot --shielded-vtpm --shielded-integrity-monitoring \
  --metadata enable-oslogin=TRUE,block-project-ssh-keys=true,serial-port-enable=false \
  --metadata-from-file "user-data=${user_data}" \
  --labels "$labels"

cat >&2 <<EOF

Next steps:
  - Wait for the install (serial output is off; use Cloud Logging or 'gcloud compute ssh --tunnel-through-iap'
    after allowing 35.235.240.0/20 on tcp:22 at a priority below 1000).
  - Check from inside the VPC: curl -fsS -o /dev/null -w '%{http_code}\n' http://<internal-ip>/
  - Delete: gcloud compute instances delete ${name}-edge --zone ${zone} --project ${project}
    (then the firewall rules, the service account and its secret bindings).
EOF
