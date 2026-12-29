#!/usr/bin/env bash
# Install the pinned Gradle distribution into DEST (COP-171).
#
# Usage: tools/ffi/install-gradle.sh DEST
#
# Prints the directory to add to PATH (DEST/gradle-9.7.1/bin). The download is
# checked against the sha256 pinned below; a mismatch stops the script before
# anything is unpacked. COPPA_INSTALL_ARCHIVE=/path/to/gradle-9.7.1-bin.zip
# uses a local copy instead of downloading, checked against the same sha256.
# The Kotlin sample (bindings/kotlin-sample) has no Gradle wrapper, so CI and
# developers take Gradle from here (docs/RELEASING.md).
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 DEST" >&2
  exit 64
fi
dest=$1

GRADLE_VERSION=9.7.1
GRADLE_URL="https://services.gradle.org/distributions/gradle-${GRADLE_VERSION}-bin.zip"
GRADLE_SHA256=acd53f1edaf02f1a8ff99879f8a34b302661a057d9b063ae9e35b552f804d20a

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

archive="$tmp/gradle.zip"
if [ -n "${COPPA_INSTALL_ARCHIVE:-}" ]; then
  cp "$COPPA_INSTALL_ARCHIVE" "$archive"
else
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-delay 5 -o "$archive" "$GRADLE_URL"
fi
if ! echo "$GRADLE_SHA256  $archive" | sha256sum -c --quiet - >/dev/null 2>&1; then
  echo "error: sha256 mismatch for $GRADLE_URL" >&2
  exit 1
fi

mkdir -p "$dest"
dest=$(cd "$dest" && pwd)
# Replace an earlier install: unzip would stop to ask about each file it holds.
rm -rf "${dest:?}/gradle-${GRADLE_VERSION}"
unzip -q "$archive" -d "$dest"
bin="$dest/gradle-${GRADLE_VERSION}/bin"
if [ ! -x "$bin/gradle" ]; then
  echo "error: $bin/gradle is missing after unpacking $GRADLE_URL" >&2
  exit 1
fi
echo "$bin"
