#!/usr/bin/env bash
# Build the Ferrum Nexus container image from an exact upstream commit (ADR-0007).
#
# Ferrum Nexus publishes no container image: releases are tagged source builds
# (catalog/products/nexus.yaml, upstreamGaps). This script clones the official
# repository at exactly the requested commit, verifies HEAD, and builds the
# upstream docker/Dockerfile unmodified with docker buildx.
#
# Usage:
#   scripts/build-nexus-image.sh --commit <40-hex sha> --tag <name:tag> \
#       [--push <repository>] [--platform <platform[,platform]>]
#
# Output contract (render-contract / CLI): exactly one JSON line on stdout.
#   without --push: {"image":"<name:tag>","id":"sha256:<image id>"}   (image loaded locally)
#   with --push:    {"reference":"<repository>@sha256:<manifest digest>"} (pushed, not loaded)
# Everything else goes to stderr.
#
# Notes:
#   * Without --push the image is loaded into the local Docker image store, which
#     accepts a single platform. Multi-platform builds need --push and a buildx
#     builder that supports them (docker-container driver; select it with BUILDX_BUILDER).
#   * With --push the image is pushed as <repository>:<tag part of --tag>; registry
#     credentials come from the Docker credential store (docker login), never argv.
set -euo pipefail

readonly NEXUS_GIT_URL="https://github.com/ferrum-edge/ferrum-nexus.git"
readonly DOCKERFILE="docker/Dockerfile"

log() { printf 'build-nexus-image: %s\n' "$*" >&2; }
die() { log "error: $*"; exit 1; }

usage() {
  cat >&2 <<'USAGE'
usage: scripts/build-nexus-image.sh --commit <sha> --tag <name:tag> [--push <repository>] [--platform <p>]

  --commit <sha>         full 40-character commit of https://github.com/ferrum-edge/ferrum-nexus
  --tag <name:tag>       local image name and tag, e.g. ferrum-bastion/nexus:1.6.0-b055ae5
  --push <repository>    push to <repository>:<tag> and print the digest reference instead of loading
  --platform <p>         buildx platform(s), e.g. linux/amd64 (several only with --push)
USAGE
}

commit=""
tag=""
push_repo=""
platform=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --commit) [ "$#" -ge 2 ] || die "--commit needs a value"; commit="$2"; shift 2 ;;
    --tag) [ "$#" -ge 2 ] || die "--tag needs a value"; tag="$2"; shift 2 ;;
    --push) [ "$#" -ge 2 ] || die "--push needs a value"; push_repo="$2"; shift 2 ;;
    --platform) [ "$#" -ge 2 ] || die "--platform needs a value"; platform="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage; die "unknown argument: $1" ;;
  esac
done

[ -n "$commit" ] || { usage; die "--commit is required"; }
[ -n "$tag" ] || { usage; die "--tag is required"; }
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || die "--commit must be a full 40-character lowercase hex sha"
# name[:port]/path:tag with a mandatory tag; no digest.
[[ "$tag" =~ ^[a-z0-9]([a-z0-9._/:-]*[a-z0-9])?:[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$ ]] \
  || die "--tag must be <name>:<tag> (lowercase name, explicit tag, no digest)"
tag_part="${tag##*:}"
if [ -n "$push_repo" ]; then
  [[ "$push_repo" =~ ^[a-z0-9]([a-z0-9._/:-]*[a-z0-9])?$ ]] || die "--push must be a repository without tag or digest"
  last_component="${push_repo##*/}"
  case "$last_component" in *:*) die "--push must not include a tag" ;; esac
fi
if [ -n "$platform" ]; then
  [[ "$platform" =~ ^[a-z0-9/,._-]+$ ]] || die "--platform has unexpected characters"
  if [ -z "$push_repo" ] && [[ "$platform" == *,* ]]; then
    die "several platforms need --push (the local image store loads one platform)"
  fi
fi

command -v git >/dev/null 2>&1 || die "git is required"
command -v docker >/dev/null 2>&1 || die "docker is required"
docker buildx version >/dev/null 2>&1 || die "docker buildx is required"

workdir="$(mktemp -d "${TMPDIR:-/tmp}/bastion-nexus-build.XXXXXX")"
cleanup() { rm -rf "$workdir"; }
trap cleanup EXIT

src="$workdir/src"
log "fetching $NEXUS_GIT_URL at $commit"
git init --quiet "$src" >&2
git -C "$src" remote add origin "$NEXUS_GIT_URL" >&2
# GitHub serves any reachable commit by sha; fall back to a full clone otherwise.
if ! git -C "$src" -c protocol.version=2 fetch --quiet --depth 1 origin "$commit" >&2; then
  log "shallow fetch by sha failed; fetching full history"
  git -C "$src" fetch --quiet --tags origin >&2
fi
# COPY keeps the file modes, and Nexus does not always run as the image's own user (on a VM it is uid 65531), so
# the caller's umask must not decide them. Only the checkout gets these modes; $workdir stays private (0700).
(umask 022 && git -C "$src" -c advice.detachedHead=false checkout --quiet --detach "$commit" >&2)
head="$(git -C "$src" rev-parse HEAD)"
[ "$head" = "$commit" ] || die "checked out $head, expected $commit"
[ -f "$src/$DOCKERFILE" ] || die "$DOCKERFILE not found at $commit"
log "verified HEAD $head"

created="$(git -C "$src" show -s --format=%cI HEAD)"
source_date_epoch="$(git -C "$src" show -s --format=%ct HEAD)"

build_args=(
  buildx build
  --file "$src/$DOCKERFILE"
  --build-arg "SOURCE_DATE_EPOCH=$source_date_epoch"
  --label "org.opencontainers.image.source=$NEXUS_GIT_URL"
  --label "org.opencontainers.image.revision=$commit"
  --label "org.opencontainers.image.created=$created"
  --label "org.opencontainers.image.title=ferrum-nexus"
  --label "com.ferrumedge.bastion.build=scripts/build-nexus-image.sh"
  --metadata-file "$workdir/metadata.json"
)
if [ -n "$platform" ]; then
  build_args+=(--platform "$platform")
fi

if [ -n "$push_repo" ]; then
  push_ref="$push_repo:$tag_part"
  log "building and pushing $push_ref"
  docker "${build_args[@]}" --tag "$push_ref" --push "$src" >&2
  digest="$(sed -n 's/.*"containerimage\.digest"[[:space:]]*:[[:space:]]*"\(sha256:[0-9a-f]\{64\}\)".*/\1/p' "$workdir/metadata.json" | head -n 1)"
  [ -n "$digest" ] || die "could not read the pushed manifest digest from buildx metadata"
  printf '{"reference":"%s@%s"}\n' "$push_repo" "$digest"
else
  log "building $tag (loaded into the local image store)"
  docker "${build_args[@]}" --tag "$tag" --load "$src" >&2
  image_id="$(docker image inspect --format '{{.Id}}' "$tag")"
  [[ "$image_id" =~ ^sha256:[0-9a-f]{64}$ ]] || die "unexpected image id: $image_id"
  revision="$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$tag")"
  [ "$revision" = "$commit" ] || die "built image revision label $revision does not match $commit"
  printf '{"image":"%s","id":"%s"}\n' "$tag" "$image_id"
fi
