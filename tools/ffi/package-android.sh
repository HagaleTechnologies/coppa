#!/usr/bin/env bash
# Build coppa-ffi as Android shared libraries and stage them for
# `release.py package-android` (COP-171). Run with --help for usage.
set -euo pipefail

usage() {
  cat <<'USAGE'
usage: tools/ffi/package-android.sh --ndk DIR [--target-dir DIR] [--stage DIR]

Build coppa's C library (coppa-ffi) as shared libraries for Android arm64-v8a and x86_64
(API 24) with the NDK's clang, check them, and stage DIR/<abi>/libcoppa_ffi.so for
`release.py package-android`.

  --ndk DIR         Android NDK root; tools/ffi/install-android-ndk.sh prints one
  --target-dir DIR  cargo target directory (default <repo>/target/mobile)
  --stage DIR       staging directory (default <repo>/target/mobile/jni)

Needs the rustup targets aarch64-linux-android and x86_64-linux-android.
USAGE
}

repo=$(cd "$(dirname "$0")/../.." && pwd)
ndk=
target_dir="$repo/target/mobile"
stage="$repo/target/mobile/jni"
while [ "$#" -gt 0 ]; do
  case $1 in
    --help|-h) usage; exit 0 ;;
    --ndk) [ "$#" -ge 2 ] || { usage >&2; exit 64; }; ndk=$2; shift 2 ;;
    --target-dir) [ "$#" -ge 2 ] || { usage >&2; exit 64; }; target_dir=$2; shift 2 ;;
    --stage) [ "$#" -ge 2 ] || { usage >&2; exit 64; }; stage=$2; shift 2 ;;
    *) echo "error: unknown argument $1" >&2; usage >&2; exit 64 ;;
  esac
done
if [ -z "$ndk" ]; then
  echo "error: --ndk is required" >&2
  usage >&2
  exit 64
fi

bin="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
if [ ! -d "$bin" ]; then
  echo "error: $bin is missing; is $ndk an NDK root?" >&2
  exit 1
fi

# Explicit flags, so the result does not depend on NDK defaults (decision D4).
flags="-C link-arg=-Wl,-soname,libcoppa_ffi.so -C link-arg=-Wl,-z,max-page-size=16384"
builds="aarch64-linux-android:arm64-v8a x86_64-linux-android:x86_64"

rm -rf "$stage"
mkdir -p "$stage"
for pair in $builds; do
  triple=${pair%%:*}
  abi=${pair#*:}
  env_triple=$(echo "$triple" | tr 'a-z-' 'A-Z_')
  linker="$bin/${triple}24-clang"
  [ -x "$linker" ] || { echo "error: $linker is missing" >&2; exit 1; }
  env "CARGO_TARGET_${env_triple}_LINKER=$linker" "CARGO_TARGET_${env_triple}_RUSTFLAGS=$flags" \
    cargo rustc --manifest-path "$repo/Cargo.toml" --locked --release -p coppa-ffi --lib \
    --target "$triple" --crate-type cdylib --target-dir "$target_dir" >&2
  lib="$target_dir/$triple/release/libcoppa_ffi.so"
  mkdir -p "$stage/$abi"
  cp "$lib" "$stage/$abi/libcoppa_ffi.so"
  python3 "$repo/tools/ffi/mobile.py" check-android-lib --abi "$abi" "$stage/$abi/libcoppa_ffi.so"
done
stage=$(cd "$stage" && pwd)
echo "staged $stage"
