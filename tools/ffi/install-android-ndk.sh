#!/usr/bin/env bash
# Install the pinned Android NDK into DEST (COP-171).
#
# Usage: tools/ffi/install-android-ndk.sh DEST
#
# Prints the NDK root (DEST/android-ndk-r30). The download is checked against
# the sha256 pinned below; a mismatch stops the script before anything is
# unpacked. COPPA_INSTALL_ARCHIVE=/path/to/android-ndk-r30-linux.zip uses a
# local copy instead of downloading, checked against the same sha256. To bump
# the NDK, change the URL and its sha256 together (docs/RELEASING.md).
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 DEST" >&2
  exit 64
fi
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
  echo "error: this installer fetches the linux-x86_64 NDK; this host is $(uname -s) $(uname -m)" >&2
  exit 2
fi
dest=$1

NDK_VERSION=r30
NDK_URL="https://dl.google.com/android/repository/android-ndk-${NDK_VERSION}-linux.zip"
NDK_SHA256=753611f410d002cfcd3f3dc2ef49aad532089d3180b436c060a90bf0fcb64df2

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

archive="$tmp/ndk.zip"
if [ -n "${COPPA_INSTALL_ARCHIVE:-}" ]; then
  cp "$COPPA_INSTALL_ARCHIVE" "$archive"
else
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 5 -o "$archive" "$NDK_URL"
fi
if ! echo "$NDK_SHA256  $archive" | sha256sum -c --quiet - >/dev/null 2>&1; then
  echo "error: sha256 mismatch for $NDK_URL" >&2
  exit 1
fi

mkdir -p "$dest"
dest=$(cd "$dest" && pwd)
# Replace an earlier install: unzip would stop to ask about each file it holds.
rm -rf "${dest:?}/android-ndk-${NDK_VERSION}"
unzip -q "$archive" -d "$dest"
root="$dest/android-ndk-${NDK_VERSION}"
clang="$root/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android24-clang"
if [ ! -x "$clang" ]; then
  echo "error: $clang is missing after unpacking $NDK_URL" >&2
  exit 1
fi
echo "$root"
