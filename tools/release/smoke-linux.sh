#!/usr/bin/env bash
# Check and run Linux release binaries (COP-47) and the C library (COP-277).
#
# Usage:
#   tools/release/smoke-linux.sh inspect TARGET BINDIR
#   tools/release/smoke-linux.sh run TARGET BINDIR RUNTIME_ROOT VERSION
#   tools/release/smoke-linux.sh inspect-lib TARGET PREFIX
#   tools/release/smoke-linux.sh run-lib TARGET PREFIX RUNTIME_ROOT
#
# inspect: coppa and coppad are built for TARGET, need no glibc symbol newer
#   than 2.31, link only the C library family and libasound.so.2, and do not
#   link libudev. A native build on Ubuntu 24.04 fails here (GLIBC_2.39): that
#   is the defect this check exists to stop.
# run: runs both binaries against the Debian 11 root from
#   `debian-sysroot.sh <arch> RUNTIME_ROOT --runtime` (glibc 2.31, ALSA 1.2.4):
#   x86-64 through that root's ld-2.31.so, ARM through qemu-user -L. qemu comes
#   from PATH or from $QEMU_DIR.
# inspect-lib: PREFIX is what `tools/ffi/install.sh` staged. Its
#   lib/libcoppa_ffi.so is built for TARGET, keeps the same glibc floor and
#   NEEDED set, has SONAME libcoppa_ffi.so.<major> with the major read from
#   PREFIX/include/coppa/coppa.h, resolves through both links, sits next to
#   libcoppa_ffi.a, and exports exactly the functions coppa.h declares.
# run-lib: compiles crates/coppa-ffi/examples/c/link_loopback.c with
#   `zig cc -target <triple>.2.31` against PREFIX through pkg-config, once
#   against the shared library and once against libcoppa_ffi.a, and runs both
#   on RUNTIME_ROOT's glibc as `run` does. zig comes from PATH.
set -euo pipefail

GLIBC_FLOOR=2.31
ALLOWED_NEEDED=(
  libasound.so.2 libc.so.6 libm.so.6 libpthread.so.0 libdl.so.2 librt.so.1 libgcc_s.so.1
  ld-linux-x86-64.so.2 ld-linux-aarch64.so.1 ld-linux-armhf.so.3
)
CLI_FEATURES="features: cpal-backend,file-backend,kiss-tnc"
DAEMON_FEATURES="features=ardop,cpal-backend,gpio-ptt,kiss-tnc,mdns,serial-ptt,tci,websocket"

die() {
  echo "::error::$*" >&2
  exit 1
}

usage() {
  echo "usage: $0 inspect TARGET BINDIR" >&2
  echo "       $0 run TARGET BINDIR RUNTIME_ROOT VERSION" >&2
  echo "       $0 inspect-lib TARGET PREFIX" >&2
  echo "       $0 run-lib TARGET PREFIX RUNTIME_ROOT" >&2
  exit 64
}

machine_for() {
  case $1 in
    x86_64-unknown-linux-gnu) echo "Advanced Micro Devices X86-64" ;;
    aarch64-unknown-linux-gnu) echo "AArch64" ;;
    armv7-unknown-linux-gnueabihf) echo "ARM" ;;
    *) die "unknown Linux release target $1" ;;
  esac
}

# Sets got, highest and needed for ELF file $2 built for $1, or dies.
check_elf() {
  local target=$1 f=$2 machine lib ok allowed
  machine=$(machine_for "$target")
  got=$(readelf -h "$f" | sed -n 's/^ *Machine: *//p')
  [ "$got" = "$machine" ] || die "$f is built for '$got', expected '$machine' ($target)"
  highest=$(readelf -V "$f" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/^GLIBC_//' | sort -uV | tail -n 1)
  [ -n "$highest" ] || die "$f has no GLIBC symbol versions; is it a glibc build?"
  if [ "$(printf '%s\n%s\n' "$highest" "$GLIBC_FLOOR" | sort -V | tail -n 1)" != "$GLIBC_FLOOR" ]; then
    die "$f needs GLIBC_$highest, above the $GLIBC_FLOOR floor; build with cargo zigbuild --target $target.$GLIBC_FLOOR"
  fi
  needed=$(readelf -d "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p')
  # Checked by name first so the message says why (serialport's libudev
  # feature must stay off), not just "not in the allowed set".
  if grep -qx 'libudev.so.1' <<<"$needed"; then
    die "$f links libudev.so.1; keep serialport at default-features = false"
  fi
  for lib in $needed; do
    ok=false
    for allowed in "${ALLOWED_NEEDED[@]}"; do
      if [ "$lib" = "$allowed" ]; then ok=true; fi
    done
    $ok || die "$f links $lib, which is not in the allowed set: ${ALLOWED_NEEDED[*]}"
  done
}

inspect() {
  local target=$1 bindir=$2 b f got highest needed
  machine_for "$target" >/dev/null
  for b in coppa coppad; do
    f="$bindir/$b"
    [ -f "$f" ] || die "$f is missing"
    check_elf "$target" "$f"
    echo "$f: $got, highest GLIBC_$highest, NEEDED: ${needed//$'\n'/ }"
  done
}

# COPPA_ABI_VERSION_<$2> from header $1, the way tools/ffi/install.sh reads it.
abi_from_header() {
  local value
  value=$(sed -n "s/^#define COPPA_ABI_VERSION_$2 \([0-9][0-9]*\)\$/\1/p" "$1")
  [ -n "$value" ] || die "$1 has no '#define COPPA_ABI_VERSION_$2 N' line"
  echo "$value"
}

# Every function coppa.h declares, sorted. A declaration starts on a
# COPPA_API line; deprecated ones carry the name on a later line.
header_functions() {
  awk '/^COPPA_API/{s=$0; while (s !~ /coppa_[a-z0-9_]*\(/) {if ((getline l) <= 0) break; s=s" "l}; if (match(s,/coppa_[a-z0-9_]*\(/)) print substr(s,RSTART,RLENGTH-1)}' "$1" | sort -u
}

inspect_lib() {
  local target=$1 prefix=$2 header major minor real link soname declared exports mismatch got highest needed
  machine_for "$target" >/dev/null
  header="$prefix/include/coppa/coppa.h"
  [ -f "$header" ] || die "$header is missing"
  major=$(abi_from_header "$header" MAJOR)
  minor=$(abi_from_header "$header" MINOR)
  real="$prefix/lib/libcoppa_ffi.so.$major.$minor"
  if [ ! -f "$real" ] || [ -L "$real" ]; then
    die "$real is missing or not a regular file"
  fi
  for link in "libcoppa_ffi.so.$major" libcoppa_ffi.so; do
    [ -L "$prefix/lib/$link" ] || die "$prefix/lib/$link is not a symlink"
    [ "$(readlink -f "$prefix/lib/$link")" = "$(readlink -f "$real")" ] \
      || die "$prefix/lib/$link resolves to $(readlink -f "$prefix/lib/$link"), expected $real"
  done
  [ -f "$prefix/lib/libcoppa_ffi.a" ] || die "$prefix/lib/libcoppa_ffi.a is missing"
  check_elf "$target" "$real"
  soname=$(readelf -d "$real" | sed -n 's/.*(SONAME).*\[\(.*\)\].*/\1/p')
  [ "$soname" = "libcoppa_ffi.so.$major" ] \
    || die "$real has SONAME '$soname', expected 'libcoppa_ffi.so.$major' (ABI major $major in $header)"
  declared=$(header_functions "$header")
  [ -n "$declared" ] || die "$header declares no COPPA_API functions"
  exports=$(nm -D --defined-only "$real" | awk '$2 == "T" {print $3}' | sort -u)
  if ! mismatch=$(diff <(echo "$declared") <(echo "$exports")); then
    echo "functions coppa.h declares (<) against functions $real exports (>):" >&2
    echo "$mismatch" >&2
    die "$real exports differ from the functions $header declares"
  fi
  echo "$real: $got, highest GLIBC_$highest, NEEDED: ${needed//$'\n'/ }," \
    "SONAME $soname, $(wc -l <<<"$exports") exported functions match coppa.h"
}

find_qemu() {
  local name=$1
  if [ -n "${QEMU_DIR:-}" ] && [ -x "$QEMU_DIR/$name" ]; then
    echo "$QEMU_DIR/$name"
  elif command -v "$name" >/dev/null 2>&1; then
    command -v "$name"
  else
    die "$name not found on PATH or in QEMU_DIR"
  fi
}

runner=()
# set_runner TARGET ROOT [EXTRA_LIB_DIR]: EXTRA_LIB_DIR goes first on the
# x86-64 loader's --library-path; under qemu, set LD_LIBRARY_PATH instead.
set_runner() {
  local target=$1 root=$2 extra=${3:-} loader libpath
  case $target in
    x86_64-unknown-linux-gnu)
      loader="$root/lib/x86_64-linux-gnu/ld-2.31.so"
      [ -x "$loader" ] || die "$loader is missing; run debian-sysroot.sh amd64 $root --runtime"
      libpath="$root/lib/x86_64-linux-gnu:$root/usr/lib/x86_64-linux-gnu"
      if [ -n "$extra" ]; then libpath="$extra:$libpath"; fi
      runner=("$loader" --library-path "$libpath")
      ;;
    aarch64-unknown-linux-gnu) runner=("$(find_qemu qemu-aarch64-static)" -L "$root") ;;
    armv7-unknown-linux-gnueabihf) runner=("$(find_qemu qemu-arm-static)" -L "$root") ;;
    *) die "unknown Linux release target $target" ;;
  esac
}

run() {
  local target=$1 bindir=$2 root=$3 version=$4 out line1 line3 first status
  # Absolute paths: the loopback and the daemon run from a scratch directory.
  root=$(cd "$root" && pwd)
  bindir=$(cd "$bindir" && pwd)
  set_runner "$target" "$root"
  tmp=$(mktemp -d)
  # EXIT, not RETURN: die() exits, and the scratch directory goes either way.
  trap 'rm -rf "$tmp"' EXIT

  out=$("${runner[@]}" "$bindir/coppa" --version)
  echo "$out"
  line1=$(sed -n 1p <<<"$out")
  line3=$(sed -n 3p <<<"$out")
  [ "$line1" = "coppa $version" ] || die "coppa --version line 1 is '$line1', expected 'coppa $version'"
  [ "$line3" = "$CLI_FEATURES" ] || die "coppa --version line 3 is '$line3', expected '$CLI_FEATURES'"

  out=$(cd "$tmp" && "${runner[@]}" "$bindir/coppa" loopback "Hello from Coppa" 2>&1)
  echo "$out"
  grep -qF 'PASS: Loopback test successful!' <<<"$out" || die "coppa loopback did not pass"

  out=$("${runner[@]}" "$bindir/coppad" --version)
  echo "$out"
  grep -q "^coppad $version\$" <<<"$(sed -n 1p <<<"$out")" || die "coppad --version prints '$out', expected 'coppad $version'"

  # The daemon's first log line is its build banner. With an empty config and
  # no sound card it exits 1 after that line (it cannot open the default input
  # device); a daemon that is still running at the timeout gives 124. Any other
  # status fails: 0 (it stopped by itself), a panic's 101, timeout's 125, 126 or
  # 127 (the runner could not start coppad) or a signal's 128+N.
  : > "$tmp/empty.toml"
  status=0
  (cd "$tmp" && NO_COLOR=1 timeout 30 "${runner[@]}" "$bindir/coppad" "$tmp/empty.toml" > "$tmp/coppad.log" 2>&1) || status=$?
  case $status in
    1|124) ;;
    *)
      cat "$tmp/coppad.log" >&2
      die "coppad exited with status $status; expected 1 (startup error) or 124 (timeout)"
      ;;
  esac
  first=$(sed -n 1p "$tmp/coppad.log")
  echo "$first"
  grep -qF "version=\"$version\"" <<<"$first" || die "coppad banner lacks version=\"$version\": $first"
  grep -qF "$DAEMON_FEATURES" <<<"$first" || die "coppad banner lacks $DAEMON_FEATURES: $first"
  grep -q 'git_sha="' <<<"$first" || die "coppad banner has no git_sha: $first"
  if grep -qF 'git_sha="unknown"' <<<"$first"; then
    die "coppad banner has git_sha=\"unknown\"; set COPPA_GIT_SHA for the build"
  fi
  echo "$target: smoke run passed"
}

zig_triple_for() {
  case $1 in
    x86_64-unknown-linux-gnu) echo "x86_64-linux-gnu.$GLIBC_FLOOR" ;;
    aarch64-unknown-linux-gnu) echo "aarch64-linux-gnu.$GLIBC_FLOOR" ;;
    armv7-unknown-linux-gnueabihf) echo "arm-linux-gnueabihf.$GLIBC_FLOOR" ;;
    *) die "unknown Linux release target $1" ;;
  esac
}

run_lib() {
  local target=$1 prefix=$2 root=$3 triple src out kind
  local -a cflags shared_libs static_libs
  prefix=$(cd "$prefix" && pwd)
  root=$(cd "$root" && pwd)
  triple=$(zig_triple_for "$target")
  src="$(cd "$(dirname "$0")/../.." && pwd)/crates/coppa-ffi/examples/c/link_loopback.c"
  [ -f "$src" ] || die "$src is missing"
  command -v zig >/dev/null 2>&1 || die "zig not found on PATH; run tools/release/install-zigbuild.sh"
  command -v pkg-config >/dev/null 2>&1 || die "pkg-config not found on PATH"
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT

  # Only the staged prefix is on pkg-config's search path.
  export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig"
  export PKG_CONFIG_PATH=
  read -ra cflags <<<"$(pkg-config --cflags coppa)"
  read -ra shared_libs <<<"$(pkg-config --libs coppa)"
  # With both libraries in one directory -lcoppa_ffi picks the shared one, so
  # the static link names the archive (docs/tutorials/embedding.md).
  read -ra static_libs <<<"$(pkg-config --static --libs coppa | sed 's/-lcoppa_ffi/-l:libcoppa_ffi.a/')"
  zig cc -target "$triple" -std=c11 -Wall -Wextra -Wpedantic -Werror "$src" \
    "${cflags[@]}" "${shared_libs[@]}" -o "$tmp/link_loopback_shared"
  zig cc -target "$triple" -std=c11 -Wall -Wextra -Wpedantic -Werror "$src" \
    "${cflags[@]}" "${static_libs[@]}" -o "$tmp/link_loopback_static"
  readelf -d "$tmp/link_loopback_shared" | grep -q 'NEEDED.*\[libcoppa_ffi\.so\.' \
    || die "the shared build of link_loopback.c does not need libcoppa_ffi.so"
  if readelf -d "$tmp/link_loopback_static" | grep -q 'NEEDED.*libcoppa_ffi'; then
    die "the static build of link_loopback.c still needs libcoppa_ffi.so"
  fi

  for kind in shared static; do
    if [ "$kind" = shared ]; then
      set_runner "$target" "$root" "$prefix/lib"
      out=$(cd "$tmp" && LD_LIBRARY_PATH="$prefix/lib" "${runner[@]}" "$tmp/link_loopback_$kind" 2>&1) \
        || { echo "$out" >&2; die "link_loopback ($kind) failed"; }
    else
      set_runner "$target" "$root"
      out=$(cd "$tmp" && env -u LD_LIBRARY_PATH "${runner[@]}" "$tmp/link_loopback_$kind" 2>&1) \
        || { echo "$out" >&2; die "link_loopback ($kind) failed"; }
    fi
    echo "$out"
    grep -qF 'N0BBB received 23 bytes' <<<"$out" || die "link_loopback ($kind) did not deliver the 23 bytes"
  done
  echo "$target: C library smoke run passed (shared and static, glibc $GLIBC_FLOOR)"
}

[ "$#" -ge 1 ] || usage
mode=$1
shift
case $mode in
  inspect) [ "$#" -eq 2 ] || usage; inspect "$@" ;;
  run) [ "$#" -eq 4 ] || usage; run "$@" ;;
  inspect-lib) [ "$#" -eq 2 ] || usage; inspect_lib "$@" ;;
  run-lib) [ "$#" -eq 3 ] || usage; run_lib "$@" ;;
  *) usage ;;
esac
