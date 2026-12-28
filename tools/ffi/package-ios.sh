#!/usr/bin/env bash
# Build coppa-ffi as iOS static libraries and assemble CoppaFFI.xcframework
# (COP-171). Run with --help for usage.
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: tools/ffi/package-ios.sh [--target-dir DIR] [--out DIR] [--libs-only]

Build coppa's C library (coppa-ffi) as static libraries for iOS devices (aarch64-apple-ios) and
the arm64 simulator (aarch64-apple-ios-sim), minimum iOS 15.0, check them, and assemble
DIR/CoppaFFI.xcframework.

  --target-dir DIR  cargo target directory (default <repo>/target/mobile)
  --out DIR         where CoppaFFI.xcframework goes (default <repo>/target/mobile/out)
  --libs-only       build and check both libraries and stage the headers, then stop before
                    xcodebuild; works on Linux

Needs the rustup targets aarch64-apple-ios and aarch64-apple-ios-sim. Without --libs-only it
needs macOS with Xcode.
USAGE
}

repo=$(cd "$(dirname "$0")/../.." && pwd)
target_dir="$repo/target/mobile"
out="$repo/target/mobile/out"
libs_only=false
while [ "$#" -gt 0 ]; do
  case $1 in
    --help|-h) usage; exit 0 ;;
    --target-dir) [ "$#" -ge 2 ] || { usage >&2; exit 64; }; target_dir=$2; shift 2 ;;
    --out) [ "$#" -ge 2 ] || { usage >&2; exit 64; }; out=$2; shift 2 ;;
    --libs-only) libs_only=true; shift ;;
    *) echo "error: unknown argument $1" >&2; usage >&2; exit 64 ;;
  esac
done

if [ "$libs_only" = false ] && ! command -v xcodebuild >/dev/null 2>&1; then
  echo "error: assembling an XCFramework needs xcodebuild (macOS); run with --libs-only to build and check the libraries here" >&2
  exit 2
fi

export IPHONEOS_DEPLOYMENT_TARGET=15.0
mobile="$repo/tools/ffi/mobile.py"
for pair in aarch64-apple-ios:ios aarch64-apple-ios-sim:ios-simulator; do
  triple=${pair%%:*}
  platform=${pair#*:}
  cargo rustc --manifest-path "$repo/Cargo.toml" --locked --release -p coppa-ffi --lib \
    --target "$triple" --crate-type staticlib --target-dir "$target_dir" >&2
  python3 "$mobile" check-apple-lib --platform "$platform" --min-os "$IPHONEOS_DEPLOYMENT_TARGET" \
    "$target_dir/$triple/release/libcoppa_ffi.a"
done

mkdir -p "$out"
out=$(cd "$out" && pwd)
headers="$out/headers/CoppaFFI"
rm -rf "$out/headers"
mkdir -p "$headers"
cp "$repo/crates/coppa-ffi/coppa.h" "$headers/coppa.h"
printf 'module CoppaFFI {\n    header "coppa.h"\n    export *\n}\n' > "$headers/module.modulemap"
echo "staged headers in $out/headers"

if [ "$libs_only" = true ]; then
  exit 0
fi

framework="$out/CoppaFFI.xcframework"
rm -rf "$framework"
xcodebuild -create-xcframework \
  -library "$target_dir/aarch64-apple-ios/release/libcoppa_ffi.a" -headers "$out/headers" \
  -library "$target_dir/aarch64-apple-ios-sim/release/libcoppa_ffi.a" -headers "$out/headers" \
  -output "$framework" >&2
python3 "$mobile" check-xcframework "$framework"
