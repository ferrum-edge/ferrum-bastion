# shellcheck shell=bash
# Image helpers shared by tests/e2e/kubernetes/run.sh and tests/e2e/cli/kind.sh: load local copies
# of digest-pinned images into a kind node. The caller defines ROOT, WORK, NODE, log and die, and
# sets NODE_ARCH before calling load_pinned/load_built. load_built sets NEXUS_REPO/NEXUS_DIGEST.
# shellcheck source=tests/lib/suite-pins.sh
. "$ROOT/tests/lib/suite-pins.sh"
normalize_ref() {   # docker-style short name -> fully qualified (docker.io/library/...)
  local ref=$1 first=${1%%/*}
  case "$ref" in
    */*) case "$first" in *.*|*:*|localhost) printf '%s' "$ref" ;; *) printf 'docker.io/%s' "$ref" ;; esac ;;
    *) printf 'docker.io/library/%s' "$ref" ;;
  esac
}
node_ctr() { docker exec "$NODE" ctr --namespace=k8s.io "$@"; }
# Import an image archive (stdin) under the names its index annotates. No --digests: that flag adds
# `import-<date>@sha256:...` names which the CRI plugin keeps resolving after they are removed
# ("image docker.io/library/import-...: not found" at container creation).
node_import() {
  docker exec -i "$NODE" ctr --namespace=k8s.io images import --platform "linux/$NODE_ARCH" \
    --snapshotter=overlayfs - >/dev/null
}
# save_named SRC NAME: `docker save` SRC to stdout, naming the image NAME in the archive index. A
# digest-only source (repo@sha256:...) carries no io.containerd.image.name annotation.
save_named() {
  local src=$1 name=$2 dir
  dir=$(mktemp -d "$WORK/oci.XXXXXX")
  docker save "$src" | tar -x -C "$dir"
  if ! grep -F '"io.containerd.image.name"' "$dir/index.json" >/dev/null; then
    sed "s#\"annotations\":{#\"annotations\":{\"io.containerd.image.name\":\"$name\",#" "$dir/index.json" >"$dir/index.json.new"
    mv "$dir/index.json.new" "$dir/index.json"
  fi
  (cd "$dir" && tar -cf - ./*)
  rm -rf "$dir"
}
node_names() { node_ctr images ls -q | sort; }
# `ctr import --digests` also records `import-<date>@sha256:...` names (the docker-save wrapper index
# and digest-only sources). The CRI plugin resolves image IDs through those names and fails with
# "image docker.io/library/import-...: not found", so drop every such name this import created.
in_lines() {   # in_lines ITEM LIST: is ITEM one of the newline-separated LIST lines (no pipes)
  case "
$2
" in *"
$1
"*) return 0 ;; esac
  return 1
}
drop_import_names() {
  local before=$1 n
  for n in $(node_names); do
    case "$n" in
      import-*) in_lines "$n" "$before" || node_ctr images rm "$n" >/dev/null ;;
    esac
  done
}
# No early `exit` in awk: with pipefail, closing the pipe early fails the pipeline with SIGPIPE.
node_ref_for_digest() { node_ctr images ls | awk -v d="$1" '$3 == d && !f {f = $1} END {print f}'; }
node_digest_for_ref() { node_ctr images ls | awk -v r="$1" '$1 == r && !f {f = $3} END {print f}'; }

# load_pinned SRC REPO DIGEST: import SRC when the host has exactly that digest; otherwise the node
# pulls REPO@DIGEST from the registry itself (pullPolicy IfNotPresent).
load_pinned() {
  local src=$1 repo=$2 digest=$3 ref before
  if ! docker image inspect "$src" >/dev/null 2>&1; then
    log "image $src not present locally; the node will pull $repo@$digest"
    return 0
  fi
  before=$(node_names)
  save_named "$src" "$repo@$digest" | node_import
  ref=$(node_ref_for_digest "$digest")
  if [ -z "$ref" ]; then
    drop_import_names "$before"
    log "local $src does not carry index digest $digest (classic Docker store?); the node will pull $repo@$digest"
    return 0
  fi
  node_ctr images tag --force "$ref" "$repo@$digest" >/dev/null
  drop_import_names "$before"
  log "loaded $repo@$digest"
}

# load_built SRC: import a locally built image (Nexus) and pin it by the digest the node stores.
load_built() {
  local src=$1 name digest before commit
  # The commit the current suite pins (catalog/releases, catalog/products/nexus.yaml).
  commit=$(suite_commit "$ROOT" nexus) || die "could not read the suite's Nexus commit from the catalog"
  if ! docker image inspect "$src" >/dev/null 2>&1; then
    [ "${BASTION_E2E_BUILD_NEXUS:-1}" = 1 ] \
      || die "Nexus image $src not found locally (BASTION_E2E_BUILD_NEXUS=0): build it with scripts/build-nexus-image.sh"
    log "Nexus image $src not found locally; building it from ferrum-nexus@$commit"
    "$ROOT/scripts/build-nexus-image.sh" --commit "$commit" --tag "$src" --platform "linux/$NODE_ARCH" >/dev/null
  fi
  nexus_image_is_commit "$src" "$commit" || die "$src is not the suite's Nexus"
  name=$(normalize_ref "$src")
  before=$(node_names)
  docker save "$src" | node_import
  digest=$(node_digest_for_ref "$name")
  case "$digest" in sha256:*) ;; *) die "could not resolve the digest of $name inside the kind node" ;; esac
  NEXUS_REPO=${name%:*}
  NEXUS_DIGEST=$digest
  node_ctr images tag --force "$name" "$NEXUS_REPO@$NEXUS_DIGEST" >/dev/null
  drop_import_names "$before"
  log "loaded $NEXUS_REPO@$NEXUS_DIGEST"
}

