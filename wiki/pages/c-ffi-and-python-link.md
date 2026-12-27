---
id: c-ffi-and-python-link
title: What will bite you when calling coppa from C or Python?
kind: gotcha
status: current
maintainer: agent
sources:
  - crates/coppa-ffi/src/lib.rs
  - crates/coppa-ffi/cbindgen.toml
  - crates/coppa-engine/src/link.rs
  - crates/coppa-engine/src/engine.rs
  - bindings/python/coppa/_ffi.py
  - tools/ffi/install.sh
verified:
  commit: 4fa0d320f6dc9c9c8db454437fcb698407a7bdc7
  date: 2026-12-25
links:
  - overview
  - coppa-engine
---
COP-139 added readable FFI errors (`coppa_last_error`), an ABI version
(`coppa_abi_version`), the `coppa_link_*` connected-link API over
`coppa_engine::link::Link`, and a `ctypes` binding in `bindings/python`. How to
use them is in [Getting started](../../docs/tutorials/getting-started.md#using-the-c-ffi)
and [bindings/python/README.md](../../bindings/python/README.md); the design is
[ADR-011](../../docs/adr/011-cop139-library-link.md); the ABI rule is
[the C ABI decision](../../docs/DECISIONS/2026-11-03-c-abi-versioning.md); the gaps
are in [LIMITATIONS](../../docs/LIMITATIONS.md). These are the traps.

## The SONAME comes from `tools/ffi/install.sh`, not from cargo

With `-Wl,-soname,libcoppa_ffi.so.1` the linked program asks the loader for
`libcoppa_ffi.so.1`, which cargo never writes, so a SONAME in `build.rs` makes
the tutorial and the CI smoke step fail at start. The in-tree library in
`target/` therefore has no SONAME. `tools/ffi/install.sh` (COP-277) passes the
flag at install time, builds into `target/ffi-install` and refuses the
repository's `target/`, so the in-tree library never gets one. Building with
the flag into `target/debug` or `target/release` by hand brings the trap back
until the next plain build.

In an installed prefix both `libcoppa_ffi.so` and `libcoppa_ffi.a` sit in one
directory, and `-lcoppa_ffi` always takes the shared library, even with
`pkg-config --static`. A static link names the archive with
`-l:libcoppa_ffi.a`; the
[embedding guide](../../docs/tutorials/embedding.md#use-the-c-library-from-c-or-c)
shows the command.

## `struct_size` on `coppa_config_t` is a semver major

Adding a field to the public `CoppaConfig` fails `cargo-semver-checks`
(`constructible_struct_adds_field`) and breaks compiled callers. New extensible
structs start with `uint32_t struct_size` instead; `coppa_config_t` waits for
the next ABI major.

## The busy wait is a setter, and `channel_busy` is not the hold

ABI 1 freezes `coppa_link_config_t`'s layout
([decision 3](../../docs/DECISIONS/2026-11-03-c-abi-versioning.md)), so
COP-309 gave C the wait as `coppa_link_set_busy_wait` at ABI 1.3 instead of a
config field; Rust has the `LinkConfig::busy_wait` field and Python the
`busy_wait_ms` keyword over the setter. The setter applies to the next
successful dial only. The wait is off by default. `channel_busy` returns the
detector's current reading, but after a busy-to-clear reading the call still
holds for the turnaround plus 500 ms, so it can read clear while the call
waits. It keeps its last reading while the link transmits. Reason 6
(`ChannelBusy`) means the first request never keyed; a held retry that hits
the bound ends with `HandshakeFailed`. See
[ADR-011](../../docs/adr/011-cop139-library-link.md) decision 9.

## An ABI minor bump touches more than the constant

COP-308 took the C ABI from 1.1 to 1.2, and COP-309 from 1.2 to 1.3. Each of
these changed with them:

- `COPPA_ABI_VERSION_MINOR` in `crates/coppa-ffi/src/lib.rs` and its four test
  pins (two in `test_abi_version_matches_constants`, the `#define` line in
  `test_checked_in_header_declares_version_accessors` and
  `test_checked_in_header_documents_abi_and_threads`).
- `crates/coppa-ffi/cbindgen.toml`: a rename per new struct and the preamble
  line naming the calls that need the minor; then regenerate `coppa.h`.
- `REQUIRED_ABI` and `ABI_VERSION_MINOR` in `bindings/python/coppa/_ffi.py`, their
  two pins in `bindings/python/tests/test_link.py`, and the README's ABI rule.
  Bump `REQUIRED_ABI` with the new `_DECLS` entry: `_open` resolves every name
  after `check_abi`, so an older library otherwise fails with `AttributeError`.
- The `for src in` list in `.github/workflows/ci.yml`; CI builds no other C file.

`tools/ffi/install.sh` and its test read the minor from `coppa.h`;
`bindings/python/tests/test_header_constants.py` fails until `_ffi.py` agrees.

## `build.rs` can leave a stale header

`build.rs` prints `cbindgen: skipping header generation (parse error)` and keeps
the old `coppa.h` when cbindgen cannot parse `lib.rs`. After an FFI change,
check that `coppa.h` actually changed; CI's `git diff --exit-code` step catches
a stale header only if the build regenerated it.

## Link tests are slower under `cargo test`

The streaming receiver runs on every block, silence included. Before COP-272,
the 39 link unit tests took 3.97 s in release and 26.49 s under `cargo test`,
where `coppa-engine` builds at opt-level 2. Keep link payloads small, one
exchange per test, and shorten timers through `LinkConfig`. The 30 s restart
guard and the 180 s and 375 s idle bounds are constants, not `LinkConfig`
fields, so tests of them run the real times in virtual time.

## A restarted caller gets back in only after 30 s, and only to a listener

Since COP-272 a link answers its connected peer's new CONNECT_REQ only when it
is listening and the request arrives 30 s or more after the old session was
established. It then reports `Disconnected { Remote }` before the new
`Connected`. An earlier request is ignored as a late copy, so a caller that
restarts at once can end with `HandshakeFailed` and must dial again. A link
with listening off (`set_listening(false)`, `coppa_link_listen(link, false)`,
`Link.listen(False)`) ignores every restart. Destroying a link
(`coppa_link_destroy`, `Link.close`) keys nothing, so the peer learns of it
only from the redial or from the idle rule, 180 s after it last heard this
station. `link_loopback restart` and
`test_in_process_pair_recovers_from_a_restarted_caller` wait 35 s for that
reason. The rule is
[ADR-015](../../docs/adr/015-cop271-session-restart-and-idle-liveness.md)'s,
and the residuals are in [LIMITATIONS](../../docs/LIMITATIONS.md).

## Both ends must share a profile

`CoppaCore` compresses when the profile turns compression on (`HF_STANDARD`
does, the default config does not). Since COP-274 it sends a frame raw when
the envelope would not shrink it, so the CONNECT handshake goes raw and two
links on different profiles can connect. The compression-off end then gets
envelope bytes (first byte `0xFE`) as data, with no error, starting with the
first frame the envelope shrinks. Give both ends the same profile. The rule
is SPEC §15.5, the gap is in [LIMITATIONS](../../docs/LIMITATIONS.md), and
COP-300 tracks the fix.

## C examples avoid designated initializers

Every C program CI builds also compiles as C++17, which lacks designated
initializers. Use `memset` and field assignments, and set
`cfg.struct_size = (uint32_t)sizeof cfg`.

## The v1 streaming quartet warns under `-Werror`

`coppa_start_stream`, `coppa_feed_samples`, `coppa_get_decoded` and
`coppa_stop_stream` are marked `COPPA_DEPRECATED`. A `-Werror` build that calls
them needs `#pragma GCC diagnostic ignored "-Wdeprecated-declarations"` around
the calls, as `crates/coppa-ffi/tests/c/error_strings.c` does.

## Handshake retries must leave time for the reply

The library link bounds CONNECT retries by request/response airtime plus two
configured turnarounds, with `initial_rto` as the minimum. A five-second timer
alone interrupts the level-1 ACK when the turnaround is three seconds.
Session frames also match the wire SSID as well as both callsigns, including
repeat CONNECT_REQs while accepting. See `link.rs` and the regressions
`connect_retry_waits_for_slow_turnaround_ack` and
`peer_frames_must_match_session_ssid` in `link/tests.rs`.
