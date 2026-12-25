#!/usr/bin/env bash
# Refuse a release binary that needs more than the documented minimum system
# (docs/guides/installation.md, "Supported platforms").
#
# usage: scripts/release/check-binary.sh <binary> <Rust target triple>
#
# Linux: the machine, the shared libraries and the newest glibc symbol version (readelf).
# macOS: the architecture, the deployment target and the linked libraries (lipo, otool).
set -euo pipefail

readonly MAX_GLIBC=2.28
readonly MAX_MACOS=11.0

[ "$#" -eq 2 ] || { echo "usage: $0 <binary> <Rust target triple>" >&2; exit 2; }
binary="$1"
target="$2"
die() { echo "check-binary: $binary: $*" >&2; exit 1; }
[ -f "$binary" ] || die "not a file"
# newer <a> <b>: version a is higher than version b (major.minor, further parts ignored).
newer() { awk -v a="$1" -v b="$2" 'BEGIN { split(a, x, "."); split(b, y, "."); exit !(x[1]+0 > y[1]+0 || (x[1]+0 == y[1]+0 && x[2]+0 > y[2]+0)) }'; }

case "$target" in
  *-unknown-linux-gnu)
    case "$target" in x86_64-*) machine='X86-64' ;; *) machine='AArch64' ;; esac
    readelf -hW "$binary" | grep -q "Machine:.*$machine" || die "not built for $target"
    needed="$(readelf -dW "$binary" | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p')"
    [ -n "$needed" ] || die "readelf lists no shared libraries"
    for lib in $needed; do
      case "$lib" in
        libc.so.6|libm.so.6|libgcc_s.so.1|libpthread.so.0|libdl.so.2|librt.so.1|ld-linux-x86-64.so.2|ld-linux-aarch64.so.1) ;;
        *) die "needs $lib, which a minimal system may not have" ;;
      esac
    done
    versions="$(readelf -VW "$binary" | grep -o 'GLIBC_[0-9][0-9.]*' | sort -u | sed 's/^GLIBC_//' || true)"
    [ -n "$versions" ] || die "readelf lists no glibc symbol versions"
    highest=0.0
    for v in $versions; do if newer "$v" "$highest"; then highest="$v"; fi; done
    if newer "$highest" "$MAX_GLIBC"; then die "needs glibc $highest; the documented minimum is $MAX_GLIBC"; fi
    echo "check-binary: $target needs glibc $highest (limit $MAX_GLIBC) and $(echo "$needed" | tr '\n' ' ')"
    ;;
  *-apple-darwin)
    case "$target" in x86_64-*) arch=x86_64 ;; *) arch=arm64 ;; esac
    [ "$(lipo -archs "$binary")" = "$arch" ] || die "not built for $target"
    minimum="$(otool -l "$binary" | awk '$1 == "minos" || (vm && $1 == "version") { print $2; exit } $2 == "LC_VERSION_MIN_MACOSX" { vm = 1 }')"
    [ -n "$minimum" ] || die "otool shows no deployment target"
    if newer "$minimum" "$MAX_MACOS"; then die "needs macOS $minimum; the limit is $MAX_MACOS"; fi
    foreign="$(otool -L "$binary" | sed 1d | awk '{ print $1 }' | grep -v -e '^/usr/lib/' -e '^/System/Library/' || true)"
    [ -z "$foreign" ] || die "links $foreign, which macOS does not ship"
    echo "check-binary: $target has deployment target macOS $minimum (limit $MAX_MACOS) and links only system libraries"
    ;;
  *) echo "check-binary: unknown target $target" >&2; exit 2 ;;
esac
