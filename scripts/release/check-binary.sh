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
need() { local tool; for tool; do command -v "$tool" >/dev/null 2>&1 || die "$tool is required to inspect it"; done; }
# inspect <command...>: its output in $report. A failing tool may have printed only a part, so its
# status is checked before anything is read from the output.
inspect() { report="$("$@" "$binary")" || die "$* failed"; }
# newer <a> <b>: version a is higher than version b (major.minor, further parts ignored).
newer() {
  local a="$1.0" b="$2.0" a_minor b_minor
  a_minor="${a#*.}" b_minor="${b#*.}"
  a="${a%%.*}" b="${b%%.*}" a_minor="${a_minor%%.*}" b_minor="${b_minor%%.*}"
  [ "$a" -gt "$b" ] || { [ "$a" -eq "$b" ] && [ "$a_minor" -gt "$b_minor" ]; }
}
need awk sort

case "$target" in
  *-unknown-linux-gnu)
    need readelf
    case "$target" in x86_64-*) machine='X86-64' ;; *) machine='AArch64' ;; esac
    inspect readelf -hW
    case "$report" in *Machine:*"$machine"*) ;; *) die "not built for $target" ;; esac
    inspect readelf -dW
    needed="$(awk -F'[][]' '/\(NEEDED\)/ { print $2 }' <<<"$report")"
    [ -n "$needed" ] || die "readelf lists no shared libraries"
    for lib in $needed; do
      case "$lib" in
        libc.so.6|libm.so.6|libgcc_s.so.1|libpthread.so.0|libdl.so.2|librt.so.1|ld-linux-x86-64.so.2|ld-linux-aarch64.so.1) ;;
        *) die "needs $lib, which a minimal system may not have" ;;
      esac
    done
    inspect readelf -VW
    versions="$(awk '{ while (match($0, /GLIBC_[0-9][0-9.]*/)) { print substr($0, RSTART + 6, RLENGTH - 6); $0 = substr($0, RSTART + RLENGTH) } }' <<<"$report" | sort -u)"
    [ -n "$versions" ] || die "readelf lists no glibc symbol versions"
    highest=0.0
    for v in $versions; do if newer "$v" "$highest"; then highest="$v"; fi; done
    if newer "$highest" "$MAX_GLIBC"; then die "needs glibc $highest; the documented minimum is $MAX_GLIBC"; fi
    echo "check-binary: $target needs glibc $highest (limit $MAX_GLIBC) and $(echo "$needed" | tr '\n' ' ')"
    ;;
  *-apple-darwin)
    need lipo otool
    case "$target" in x86_64-*) arch=x86_64 ;; *) arch=arm64 ;; esac
    inspect lipo -archs
    [ "$report" = "$arch" ] || die "not built for $target"
    inspect otool -l
    minimum="$(awk '!found && ($1 == "minos" || (vm && $1 == "version")) { print $2; found = 1 } $2 == "LC_VERSION_MIN_MACOSX" { vm = 1 }' <<<"$report")"
    [ -n "$minimum" ] || die "otool shows no deployment target"
    if newer "$minimum" "$MAX_MACOS"; then die "needs macOS $minimum; the limit is $MAX_MACOS"; fi
    inspect otool -L
    libraries="$(awk 'NR > 1 { print $1 }' <<<"$report")"
    [ -n "$libraries" ] || die "otool lists no libraries"
    foreign="$(awk '$1 !~ "^/(usr/lib|System/Library)/"' <<<"$libraries")"
    [ -z "$foreign" ] || die "links $foreign, which macOS does not ship"
    echo "check-binary: $target has deployment target macOS $minimum (limit $MAX_MACOS) and links only system libraries"
    ;;
  *) echo "check-binary: unknown target $target" >&2; exit 2 ;;
esac
