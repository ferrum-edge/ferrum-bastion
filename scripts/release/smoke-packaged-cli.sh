#!/usr/bin/env bash
# Exercise an extracted release the way a new user does, without a checkout, container engine,
# cluster or network: start a stack in an empty directory, then plan the shipped examples.
#
# usage: scripts/release/smoke-packaged-cli.sh <ferrum-bastion> <extracted bundles directory> <version>
#
# Runs in the oldest supported systems, so it uses only Bash 3.2, coreutils and grep.
set -euo pipefail

[ "$#" -eq 3 ] || { echo "usage: $0 <ferrum-bastion> <extracted bundles directory> <version>" >&2; exit 2; }
bin="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
bundles="$(cd "$2" && pwd)"
version="$3"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/home"

die() { echo "smoke-packaged-cli: $*" >&2; exit 1; }
# bastion <expected exit> <args...>: a clean environment, so nothing of the caller's leaks in.
bastion() {
  local want="$1" rc=0
  shift
  env -i PATH=/usr/bin:/bin HOME="$work/home" "$bin" "$@" >"$work/out" 2>&1 </dev/null || rc=$?
  if [ "$rc" != "$want" ]; then
    cat "$work/out" >&2
    die "ferrum-bastion $* exited $rc, expected $want (in $PWD)"
  fi
}
# example <name> <environment>: the commands of the quick starts up to, not including, deploy.
example() {
  cp -R "$bundles/examples/$1" "$work/$1"
  cd "$work/$1"
  bastion 0 validate
  bastion 3 lock --check
  bastion 0 lock
  bastion 0 lock --check
  bastion 0 plan --env "$2"
  bastion 0 render --env "$2"
  [ -d rendered ] || die "$1: render wrote nothing"
  echo "ok: example $1 ($2)"
}

[ "$(env -i "$bin" --version)" = "ferrum-bastion $version" ] || die "$("$bin" --version) is not version $version"

mkdir "$work/new-stack"
cd "$work/new-stack"
bastion 0 init --profile local --target compose
bastion 0 validate
bastion 0 lock
bastion 0 plan --env dev -o json
grep -q '"kind": *"Plan"' "$work/out" || die "plan -o json printed no Plan document"
bastion 0 render --env dev
[ -f rendered/new-stack/dev/local/compose.yaml ] || die "render wrote no compose.yaml"
echo "ok: init to render in an empty directory"

example local-compose dev
example kubernetes-evaluation evaluation
example kubernetes-api-management staging
for stack in "$bundles"/examples/*/ferrum-stack.yaml; do
  bastion 0 --stack "$stack" --state-dir "$work/state" validate
done
echo "ok: every shipped example validates"
