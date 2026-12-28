#!/usr/bin/env bash
# Build coppa's C library and install it for C and C++ programs (COP-277).
#
# Installs, below $DESTDIR$PREFIX:
#   include/coppa/coppa.h
#   lib/libcoppa_ffi.so.MAJOR.MINOR   (SONAME libcoppa_ffi.so.MAJOR)
#   lib/libcoppa_ffi.so.MAJOR -> libcoppa_ffi.so.MAJOR.MINOR
#   lib/libcoppa_ffi.so -> libcoppa_ffi.so.MAJOR
#   lib/libcoppa_ffi.a
#   lib/pkgconfig/coppa.pc            (from tools/ffi/coppa.pc.in)
#
# MAJOR and MINOR are COPPA_ABI_VERSION_MAJOR and _MINOR from
# crates/coppa-ffi/coppa.h; Version in coppa.pc is [workspace.package] version
# from Cargo.toml. The SONAME is a link argument given here, not in build.rs:
# the build goes to its own target directory, so the unversioned in-tree
# library that the tutorial and CI link with -Ltarget/debug stays as it is
# (docs/DECISIONS/2026-12-24-c-library-install-and-developer-archives.md).
# The release workflow runs this script at the glibc 2.31 floor and packs its
# output into coppa-dev-<version>-<target>.tar.gz.
set -euo pipefail

usage_text() {
  cat <<EOF
usage: tools/ffi/install.sh [--prefix DIR] [--target-dir DIR] [--target TRIPLE] [--cargo PROGRAM]
                            [--relocatable] [--lib-dir DIR --static-libs FLAGS]

Build coppa's C library (coppa-ffi) and install it for C and C++ programs on Linux.

  --prefix DIR        absolute install prefix, no spaces (default /usr/local)
  --target-dir DIR    cargo target directory for the build (default <repo>/target/ffi-install);
                      the repository's own target/ is refused
  --target TRIPLE     cargo target, e.g. aarch64-unknown-linux-gnu.2.31 (default: the host)
  --cargo PROGRAM     program whose \`rustc\` subcommand builds (default cargo; e.g. cargo-zigbuild)
  --relocatable       write prefix=\${pcfiledir}/../.. into coppa.pc (for archives)
  --lib-dir DIR       do not build; install DIR/libcoppa_ffi.so and DIR/libcoppa_ffi.a
  --static-libs FLAGS Libs.private for coppa.pc; required with --lib-dir

DESTDIR, if set, is prepended to every installed path and never written into coppa.pc.
EOF
}

# Exit 64 (EX_USAGE) for anything wrong with the command line.
usage_error() {
  echo "error: $*" >&2
  echo "usage: tools/ffi/install.sh [--prefix DIR] [--target-dir DIR] [--target TRIPLE] [--cargo PROGRAM] [--relocatable] [--lib-dir DIR --static-libs FLAGS]" >&2
  exit 64
}

die() {
  echo "error: $*" >&2
  exit 1
}

repo=$(cd "$(dirname "$0")/../.." && pwd)
header="$repo/crates/coppa-ffi/coppa.h"
manifest="$repo/Cargo.toml"
template="$repo/tools/ffi/coppa.pc.in"

prefix=/usr/local
target_dir=""
target=""
cargo=cargo
relocatable=false
lib_dir=""
lib_dir_set=false
static_libs=""
static_libs_set=false

need_value() {
  [ "$2" -ge 2 ] || usage_error "$1 needs a value"
}

while [ "$#" -gt 0 ]; do
  case $1 in
    -h|--help) usage_text; exit 0 ;;
    --prefix) need_value "$1" "$#"; prefix=$2; shift 2 ;;
    --target-dir) need_value "$1" "$#"; target_dir=$2; shift 2 ;;
    --target) need_value "$1" "$#"; target=$2; shift 2 ;;
    --cargo) need_value "$1" "$#"; cargo=$2; shift 2 ;;
    --relocatable) relocatable=true; shift ;;
    --lib-dir) need_value "$1" "$#"; lib_dir=$2; lib_dir_set=true; shift 2 ;;
    --static-libs) need_value "$1" "$#"; static_libs=$2; static_libs_set=true; shift 2 ;;
    *) usage_error "unknown option: $1" ;;
  esac
done

# pkg-config splits variables on whitespace, so a prefix with a space cannot
# be written into coppa.pc.
case $prefix in
  /*) ;;
  *) usage_error "--prefix must be an absolute path without spaces: $prefix" ;;
esac
if [[ $prefix =~ [[:space:]] ]]; then
  usage_error "--prefix must be an absolute path without spaces: $prefix"
fi
if [ "$prefix" != / ]; then
  prefix=${prefix%/}
fi
if $lib_dir_set && ! $static_libs_set; then
  usage_error "--lib-dir needs --static-libs (the Libs.private line for coppa.pc)"
fi
if $static_libs_set && ! $lib_dir_set; then
  usage_error "--static-libs is only for --lib-dir; a build takes Libs.private from rustc"
fi
if [ -z "$target_dir" ]; then
  target_dir="$repo/target/ffi-install"
fi
# A SONAME'd libcoppa_ffi.so in target/debug or target/release breaks every
# program linked with -Ltarget/... -lcoppa_ffi until the next plain build.
target_dir=$(realpath -m -- "$target_dir")
if [ "$target_dir" = "$(realpath -m -- "$repo/target")" ]; then
  usage_error "--target-dir $target_dir would overwrite the in-tree library that the tutorial links; use another directory"
fi

system=$(uname -s)
if [ "$system" != Linux ]; then
  echo "error: tools/ffi/install.sh installs the Linux library only (this system is $system); see docs/LIMITATIONS.md" >&2
  exit 2
fi
command -v readelf >/dev/null 2>&1 || die "readelf not found; install binutils"

abi_field() {
  sed -n "s/^#define COPPA_ABI_VERSION_$1 \\([0-9][0-9]*\\)\$/\\1/p" "$header"
}

[ -f "$header" ] || die "missing input: $header"
[ -f "$template" ] || die "missing input: $template"
major=$(abi_field MAJOR)
minor=$(abi_field MINOR)
[ -n "$major" ] || die "$header has no '#define COPPA_ABI_VERSION_MAJOR <number>' line"
[ -n "$minor" ] || die "$header has no '#define COPPA_ABI_VERSION_MINOR <number>' line"

[ -f "$manifest" ] || die "missing input: $manifest"
version=$(awk '
  /^\[/ { in_pkg = ($0 == "[workspace.package]") }
  in_pkg && /^version[ \t]*=[ \t]*"/ { sub(/^version[ \t]*=[ \t]*"/, ""); sub(/".*$/, ""); print; exit }
' "$manifest")
[ -n "$version" ] || die "$manifest has no [workspace.package] version"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

soname="libcoppa_ffi.so.$major"
if $lib_dir_set; then
  src_dir=$lib_dir
  libs_private=$static_libs
else
  # --target-dir wins over CARGO_TARGET_DIR; CARGO_BUILD_TARGET would move
  # the output to <target-dir>/<triple>/release, so it only counts via --target.
  unset CARGO_BUILD_TARGET
  build=("$cargo" rustc --locked -p coppa-ffi --release --lib --target-dir "$target_dir")
  if [ -n "$target" ]; then
    build+=(--target "$target")
    # cargo-zigbuild takes TRIPLE.GLIBC (e.g. .2.31) but writes to <triple>/.
    triple=$target
    if [[ $triple =~ ^([^.]+)\.[0-9]+\.[0-9]+$ ]]; then
      triple=${BASH_REMATCH[1]}
    fi
    src_dir="$target_dir/$triple/release"
  else
    src_dir="$target_dir/release"
  fi
  build+=(-- -C "link-arg=-Wl,-soname,$soname" --print native-static-libs)
  log="$scratch/build.log"
  # Plain text, so the native-static-libs note can be parsed; cargo replays
  # it even when nothing is rebuilt.
  (cd "$repo" && CARGO_TERM_COLOR=never "${build[@]}" 2>&1) | tee "$log" >&2
  libs_private=$(sed -n 's/^note: native-static-libs: *//p' "$log" | tail -n 1 | sed 's/[[:space:]]*$//')
  [ -n "$libs_private" ] || die "the build printed no 'note: native-static-libs:' line, so coppa.pc would have no Libs.private"
  # build.rs regenerates coppa.h; the SONAME above used the old major.
  new_major=$(abi_field MAJOR)
  if [ "$new_major" != "$major" ]; then
    die "coppa.h changed during the build (ABI major $major -> $new_major); commit the regenerated header and run again"
  fi
  minor=$(abi_field MINOR)
  [ -n "$minor" ] || die "$header has no '#define COPPA_ABI_VERSION_MINOR <number>' line"
fi

[ -n "$libs_private" ] || die "Libs.private is empty; give --static-libs the flags rustc prints as native-static-libs"
so="$src_dir/libcoppa_ffi.so"
archive="$src_dir/libcoppa_ffi.a"
for f in "$so" "$archive"; do
  [ -f "$f" ] || die "missing input: $f"
done
got=$(readelf -d "$so" | sed -n 's/.*(SONAME).*\[\(.*\)\].*/\1/p')
if [ "$got" != "$soname" ]; then
  die "$so has SONAME '$got' but coppa.h says ABI major $major; build it with -C link-arg=-Wl,-soname,$soname"
fi

if $relocatable; then
  # A pkg-config variable, written as it is.
  pc_prefix="\${pcfiledir}/../.."
else
  pc_prefix=$prefix
fi
# Literal substitution: the quoted replacement keeps '&', '|' and '\' in a
# prefix as they are (bash 5.2 would otherwise expand an unquoted '&').
pc="$scratch/coppa.pc"
while IFS= read -r line || [ -n "$line" ]; do
  line=${line//@PREFIX@/"$pc_prefix"}
  line=${line//@VERSION@/"$version"}
  line=${line//@ABI_MAJOR@/"$major"}
  line=${line//@ABI_MINOR@/"$minor"}
  line=${line//@LIBS_PRIVATE@/"$libs_private"}
  printf '%s\n' "$line"
done <"$template" >"$pc"
if grep -q '@[A-Z_]*@' "$pc"; then
  die "$template has a placeholder install.sh does not fill: $(grep -o '@[A-Z_]*@' "$pc" | head -n 1)"
fi

dest="${DESTDIR:-}$prefix"
real="libcoppa_ffi.so.$major.$minor"
install -d "$dest/include/coppa" "$dest/lib/pkgconfig"
install -m 0644 "$header" "$dest/include/coppa/coppa.h"
install -m 0755 "$so" "$dest/lib/$real"
ln -sfn "$real" "$dest/lib/$soname"
ln -sfn "$soname" "$dest/lib/libcoppa_ffi.so"
install -m 0644 "$archive" "$dest/lib/libcoppa_ffi.a"
install -m 0644 "$pc" "$dest/lib/pkgconfig/coppa.pc"

if [ "$dest" = "$pc_prefix" ]; then
  echo "installed coppa $version (C ABI $major.$minor) into $dest"
else
  echo "installed coppa $version (C ABI $major.$minor) into $dest (coppa.pc says prefix=$pc_prefix)"
fi
echo "  include/coppa/coppa.h"
echo "  lib/$real"
echo "  lib/$soname -> $real"
echo "  lib/libcoppa_ffi.so -> $soname"
echo "  lib/libcoppa_ffi.a"
echo "  lib/pkgconfig/coppa.pc"
echo "to use it: export PKG_CONFIG_PATH=$prefix/lib/pkgconfig"
echo "           export LD_LIBRARY_PATH=$prefix/lib (or run ldconfig for a system prefix)"
