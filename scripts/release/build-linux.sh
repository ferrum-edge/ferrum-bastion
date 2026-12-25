#!/usr/bin/env bash
# Build the Linux CLI against glibc 2.28, whatever the runner's own glibc is.
#
# usage: scripts/release/build-linux.sh <x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu>
#
# The compiler and linker come from the digest-pinned manylinux_2_28 image (AlmaLinux 8, glibc
# 2.28); the Rust toolchain is the runner's, mounted read-only. Crates are fetched first, so the
# build itself has no network. The binary lands in target/<target>/release/ as usual.
# scripts/release/check-binary.sh then proves the floor from the binary.
set -euo pipefail

# Tag 2026.12.24-1 of both repositories.
case "${1:-}" in
  x86_64-unknown-linux-gnu)
    image="quay.io/pypa/manylinux_2_28_x86_64@sha256:bebc4d849e2a03ded5255f6ab2bc20accf34e892eb2f2e5d9d8341acf8836058" ;;
  aarch64-unknown-linux-gnu)
    image="quay.io/pypa/manylinux_2_28_aarch64@sha256:d2196af56918e44fe6bac0940fd5b8eeb5ca320fa0e451b1eb314780f7516ace" ;;
  *) echo "usage: $0 <x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu>" >&2; exit 2 ;;
esac
target="$1"
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

cargo fetch --locked --target "$target"
# shellcheck disable=SC2016 # expanded inside the container
docker run --rm --network none --user "$(id -u):$(id -g)" \
  --volume "$PWD:/src" --workdir /src \
  --volume "$(rustc --print sysroot):/rust:ro" \
  --volume "${CARGO_HOME:-$HOME/.cargo}:/cargo" \
  --env CARGO_HOME=/cargo --env HOME=/tmp --env CC=gcc --env TARGET="$target" \
  --env CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=gcc \
  --env CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=gcc \
  "$image" \
  bash -c 'PATH="/rust/bin:$PATH" exec cargo build --locked --offline --release --target "$TARGET" -p ferrum-bastion'
