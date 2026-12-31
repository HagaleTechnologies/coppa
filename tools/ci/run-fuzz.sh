#!/usr/bin/env bash
# COP-310: the fuzz toolchain and fuzz runs. Subcommands:
#   install  the pinned nightly toolchain and cargo-fuzz, both checksum-verified
#   smoke    every target, fixed seed and run count (ci-full.yml "Fuzz smoke")
#   deep     random seed, FUZZ_SECONDS per target (fuzz-deep.yml)
# FUZZ_TARGETS (space-separated) narrows smoke or deep. Update the date, version,
# URLs and checksums together.
set -euo pipefail
nightly_date=2026-12-20
nightly_manifest_sha256=e62e06a7a121c324ebd64ba2b1695cec220539ca3d00035966e1a83bb7f448fc
cargo_fuzz_version=0.13.2
cargo_fuzz_sha256=b5b704018b63e0f151c17a057ac53b5111e1db545d1b9f72fee79f08a545931c
toolchain=nightly-$nightly_date
# cargo-fuzz's release binary is musl; without --target it builds for musl and fails.
triple=x86_64-unknown-linux-gnu
smoke_cap_seconds=30
root=$(cd "$(dirname "$0")/../.." && pwd)
manifest=${FUZZ_MANIFEST:-$root/fuzz/Cargo.toml}
seeds=${FUZZ_SEEDS_DIR:-$root/fuzz/seeds}
bin_dir=${FUZZ_BIN_DIR:-$root/fuzz/target/$triple/release}
out=${FUZZ_OUT:-${RUNNER_TEMP:-/tmp}/fuzz-artifacts}
mode=${1:-}

# Smoke run counts: each target finishes well under smoke_cap_seconds
# (docs/testing/full-ci.md, COP-310 fuzz smoke). A new target needs a line here.
smoke_runs() {
  case "$1" in
    fuzz_callsign|fuzz_outer_packet|fuzz_mac_stack|fuzz_floor_broadcast|fuzz_kiss|fuzz_tci) echo 200000 ;;
    fuzz_decompress) echo 100000 ;;
    fuzz_ofdm_header) echo 50000 ;;
    fuzz_agw|fuzz_host_ports) echo 20000 ;;
    fuzz_ax25_link|fuzz_websocket) echo 5000 ;;
    *) return 1 ;;
  esac
}
all_targets() { sed -n 's/^name = "\(fuzz_[a-z0-9_]*\)"$/\1/p' "$manifest"; }

install() {
  local tmp=${RUNNER_TEMP:-$(mktemp -d)}
  curl -fsSL -o "$tmp/channel-rust-nightly.toml" \
    "https://static.rust-lang.org/dist/$nightly_date/channel-rust-nightly.toml"
  echo "$nightly_manifest_sha256  $tmp/channel-rust-nightly.toml" | sha256sum -c -
  rustup toolchain install "$toolchain" --profile minimal
  curl -fsSL -o "$tmp/cargo-fuzz.tgz" \
    "https://github.com/rust-fuzz/cargo-fuzz/releases/download/$cargo_fuzz_version/cargo-fuzz-$cargo_fuzz_version-x86_64-unknown-linux-musl.tar.gz"
  echo "$cargo_fuzz_sha256  $tmp/cargo-fuzz.tgz" | sha256sum -c -
  # Cargo finds subcommands in $CARGO_HOME/bin even when it is not on PATH.
  mkdir -p "${CARGO_HOME:-$HOME/.cargo}/bin"
  tar -xzf "$tmp/cargo-fuzz.tgz" -C "${CARGO_HOME:-$HOME/.cargo}/bin" cargo-fuzz
  cargo "+$toolchain" fuzz --version
}

# Targets to run: FUZZ_TARGETS if set (each must be a [[bin]]), else all.
selected() {
  local all list t
  all=$(all_targets)
  list=${FUZZ_TARGETS:-$all}
  for t in $list; do
    grep -qx -- "$t" <<<"$all" || { echo "::error::unknown fuzz target '$t'" >&2; exit 2; }
  done
  echo "$list"
}
preflight() {
  local t
  for t in "$@"; do
    if [ "$mode" = smoke ] && ! smoke_runs "$t" >/dev/null; then
      echo "::error::no smoke run count for $t in tools/ci/run-fuzz.sh"; exit 2
    fi
    if [ ! -d "$seeds/$t" ] || [ -z "$(ls -A "$seeds/$t")" ]; then
      echo "::error::no seed corpus in fuzz/seeds/$t"; exit 2
    fi
  done
}
build() {
  (cd "$root" && cargo "+$toolchain" test --locked -p coppa-codec --features _fuzzing --lib fuzzing::)
  (cd "$root/fuzz" && cargo "+$toolchain" fuzz build -O -a --target "$triple")
}
run_target() {  # target, then libFuzzer flags
  local t=$1 start=$SECONDS rc=0
  shift
  mkdir -p "$work/corpus/$t" "$out/$t"
  cp -R "$seeds/$t/." "$work/corpus/$t/"
  "$bin_dir/$t" "$@" -timeout=25 -rss_limit_mb=2048 -max_len=4096 -print_final_stats=1 \
    -artifact_prefix="$out/$t/" "$work/corpus/$t" >"$work/$t.log" 2>&1 || rc=$?
  printf 'fuzz-%s target=%s seconds=%s exit=%s\n' "$mode" "$t" "$((SECONDS - start))" "$rc"
  if [ "$rc" -ne 0 ]; then
    cp "$work/$t.log" "$out/$t/fuzz.log"
    tail -n 60 "$work/$t.log"
    echo "::error::fuzz target $t failed (exit $rc); its input and log are in the uploaded artifact"
  fi
  return "$rc"
}

case "$mode" in
  install) install; exit 0 ;;
  smoke|deep) ;;
  *) echo "Usage: $0 {install|smoke|deep}" >&2; exit 2 ;;
esac
if [ "$mode" = deep ]; then
  seconds=${FUZZ_SECONDS:-600}
  if ! [[ "$seconds" =~ ^[0-9]+$ ]] || [ "$seconds" -lt 1 ] || [ "$seconds" -gt 3600 ]; then
    echo "::error::FUZZ_SECONDS must be a whole number from 1 to 3600"; exit 2
  fi
fi
targets=$(selected)
# One array element per validated [[bin]] name; empty output yields an empty array.
target_list=()
for t in $targets; do
  target_list+=("$t")
done
preflight "${target_list[@]}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
build
failed=0
for t in "${target_list[@]}"; do
  if [ "$mode" = smoke ]; then
    run_target "$t" -seed=1 -runs="$(smoke_runs "$t")" -entropic=0 -max_total_time="$smoke_cap_seconds" || failed=1
  else
    run_target "$t" -max_total_time="$seconds" || failed=1
    mkdir -p "$out/corpus"
    cp -R "$work/corpus/$t" "$out/corpus/"
  fi
done
exit "$failed"
