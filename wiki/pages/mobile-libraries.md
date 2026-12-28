---
id: mobile-libraries
title: What will bite you when building coppa for iOS or Android?
kind: gotcha
status: current
maintainer: agent
sources:
  - tools/ffi/mobile.py
  - tools/ffi/package-ios.sh
  - tools/ffi/package-android.sh
  - tools/ffi/install-android-ndk.sh
  - tools/release/release.py
  - .github/workflows/release.yml
verified:
  commit: d9702fc4802e55b15dcc2c84cadf6d201f66ea6a
  date: 2026-12-27
links:
  - c-ffi-and-python-link
  - release-binaries
---
COP-171 made the release workflow build `coppa-ffi` as an iOS XCFramework and
an Android AAR. The asset contract is in
[docs/RELEASING.md](../../docs/RELEASING.md#the-asset-contract), how an app uses
them is in the [embedding tutorial](../../docs/tutorials/embedding.md#use-the-library-on-ios-and-android),
the gaps are in [LIMITATIONS](../../docs/LIMITATIONS.md#cop-171-mobile-libraries),
and the reasons are in
[the decision record](../../docs/DECISIONS/2026-12-27-mobile-libraries-and-sample-hosts.md).
These are the traps.

## The simulator target is `aarch64-apple-ios-sim`

`aarch64-apple-ios` is the device. Its objects carry platform 2 (iOS), and
an Apple-silicon simulator refuses them. The simulator slice must come from
`aarch64-apple-ios-sim` (platform 7). `mobile.py check-apple-lib --platform`
tells them apart, so a swapped slice fails the `ios` job.

## The iOS libraries cross-compile on Linux, the XCFramework does not

`cargo rustc --crate-type staticlib --target aarch64-apple-ios[-sim]` works on
Linux with no Apple SDK: the staticlib is never linked. Only
`xcodebuild -create-xcframework` needs macOS. `package-ios.sh --libs-only`
stops before it, so the Mach-O checks run in a Linux container too. Rust's
own objects carry `LC_VERSION_MIN_IPHONEOS` 10.0 (device) or
`LC_BUILD_VERSION` 14.0 (simulator); only coppa's carry 15.0. The checker
takes "no higher than" the minimum, not "equal to" it.

## 16 KB pages and the SONAME are linker flags, not NDK defaults

Google Play requires 16 KB page alignment for apps targeting Android 15.
`package-android.sh` passes `-Wl,-z,max-page-size=16384` and
`-Wl,-soname,libcoppa_ffi.so` through `CARGO_TARGET_<TRIPLE>_RUSTFLAGS`, and
`check-android-lib` fails a `PT_LOAD` alignment below 16384 or a missing
SONAME. Use the target-scoped variable: plain `RUSTFLAGS` also reaches build
scripts, which run on the host.

## JNA adds ABIs the AAR does not have

An app that adds JNA (`jna@aar`) gets `libjnidispatch.so` for seven ABIs, and
the APK then claims armeabi, armeabi-v7a, mips, mips64 and x86 too, where
coppa fails to load. Set `ndk { abiFilters += listOf("arm64-v8a", "x86_64") }`
(measured in the COP-171 plan phase).

## Mobile header checks

`tools/ffi/mobile.py` reads function declarations from `coppa.h`. The iOS
and Android release jobs check the library's `coppa_*` exports against
those declarations.

Mirror integer constants named `COPPA_OK`, `COPPA_NONE_PENDING`,
`COPPA_ERR_*` or `COPPA_LINK_*` in `CoppaConstants` in the Kotlin sample's
`CoppaNative.kt`. The JVM CI step runs `HeaderConstantsTest`, which compares
those constants with `coppa.h`.

## The decoder waits for 20 ms more audio at levels 1-4

At speed levels 1-4, `coppa_next_frame` returns a frame only after one more
960-sample block follows it; at 5-8 it returns at once (measured). A sample
that encodes one frame and feeds exactly its samples sees nothing. Feed
silent blocks after it.

## Keep coppa off the audio thread, and give it the audio clock

`coppa_link_process` took up to 12.5 ms per call from C and 18.4 ms from the
JVM on a desktop Ryzen 9 5950X. Call it from a worker thread fed by ring
buffers, not from the audio callback. `coppa_link_connect` and
`coppa_link_disconnect` take a `now_ms` too: pass the worker's audio clock
(blocks times 20 ms), not wall-clock time. In the plan-phase prototype a
disconnect given wall-clock time from another thread never completed in 120 s.
