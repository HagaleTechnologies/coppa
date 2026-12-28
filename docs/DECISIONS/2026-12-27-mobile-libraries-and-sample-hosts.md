# Mobile libraries and sample hosts: an iOS XCFramework and an Android AAR built from the tag

Recorded by COP-171 on 2026-12-27. Extends
[2026-12-24-c-library-install-and-developer-archives.md](2026-12-24-c-library-install-and-developer-archives.md)
from Linux to iOS and Android.

## Context

Mobile Winlink and email clients want a modem they can embed natively, under an open and
permissive licence. coppa's C library (`coppa-ffi`) already exposes connected links (COP-139)
and has a frozen C ABI and air protocol (COP-178), but releases shipped it for Linux only and
nothing in the repository built it for a phone.

Measured in the COP-171 plan phase, on a desktop Ryzen 9 5950X in a Linux container:

- `cargo rustc --crate-type staticlib --target aarch64-apple-ios[-sim]` builds on Linux with
  no Apple SDK. Each archive held 374 arm64 objects; coppa's own carried iOS (or simulator)
  15.0, Rust's standard library objects 10.0 (device) and 14.0 (simulator). The archives need
  only `-lSystem -lc -lm`.
- The NDK r30 build with API-24 clang, `-Wl,-soname,libcoppa_ffi.so` and
  `-Wl,-z,max-page-size=16384` gave libraries that need only `libc.so`, `libm.so` and
  `libdl.so`, with 16 KB `LOAD` alignment and exactly the 36 functions `coppa.h` declares.
- One `coppa_link_process` call took up to 12.5 ms from C and 18.4 ms from the JVM.
- At speed levels 1-4, `coppa_next_frame` returns a frame only after 20 ms more audio.

## Decisions

1. **D1. No FFI change.** The release ships the library that matches its header, at C ABI
   1.3. A sample host checks for ABI 1.x with x of at least 3, the oldest ABI it is tested
   against, so a later minor bump does not force a sample edit.
2. **D2. The ticket's dependency is COP-178, already merged.** Its ABI gate and the air
   protocol 1 freeze keep a mobile release from breaking on the next coppa release.
3. **D3. iOS: a static-library XCFramework**, slices `ios-arm64` and `ios-arm64-simulator`,
   minimum iOS 15.0, module `CoppaFFI`, headers under `Headers/CoppaFFI/`. A static library
   needs no embedding and no signing. The nested header directory keeps `module.modulemap`
   from colliding with another framework's in an app's build products. If Xcode reports
   `no such module 'CoppaFFI'`, move both files to the `Headers/` root and change
   `tools/ffi/mobile.py` and its test in the same commit.
4. **D4. Android: an AAR with arm64-v8a and x86_64 shared libraries**, minimum API 24, built
   with NDK r30's API-24 clang and both linker flags above passed explicitly, so the result
   does not depend on NDK defaults. Google Play requires 16 KB pages for apps that target
   Android 15. `release.py` writes the AAR, not Gradle, so the release bytes come only from
   pinned tools (rustc and the NDK) and the AAR is reproducible under `SOURCE_DATE_EPOCH`.
5. **D5. The release jobs build on the runners that can.** `ios` builds on `macos-15` and
   `android` on `ubuntu-24.04`. `tools/ffi/mobile.py` checks every library before packaging:
   architecture, platform, minimum OS, SONAME, page alignment, linked libraries and exports
   against `coppa.h`. `publish` needs both jobs and expects ten archives.
6. **D6. Kotlin binds through JNA direct mapping**, used under its Apache-2.0 option. The AAR
   does not bundle JNA. Hand-written JNI would need C code compiled into the AAR for each ABI.
7. **D7. The Kotlin sample is two Gradle builds**: a Kotlin/JVM library that runs on a desktop
   and an AGP app that includes it, so the JVM half runs in CI without an Android SDK.
8. **D8. The Swift sample is one package with two `CoppaFFI` sources**: the XCFramework on
   Apple platforms and a system-library module map over the in-tree header on Linux.
9. **D9. The samples keep coppa calls off the audio thread** with a ring-buffered `ModemPump`
   whose worker thread is the only caller of `coppa_link_process`, `coppa_link_connect` and
   `coppa_link_disconnect`, all with the worker's audio clock.
10. **D10. Speed level 4 for the samples' link exercise and bench**, set on both ends. Level 1
    moved 1054 of 2048 bytes in 120 s; level 4 moves 2 KB in about 41 s of airtime.
11. **D11. CI does not gate on emulator or simulator timing.** A VM's scheduler would make a
    timing gate flaky; the bench fails on timing only when the person running it asks.
12. **D12. No Gradle wrapper and no Gradle dependency-verification file in the repository.**
    The wrapper jar is copied code, which decision 5 of the clean-room policy reserves for the
    owner's approval.

## Rejected alternatives

- Calling `coppa_link_process` from the audio callback, as `link_loopback.c` does: simpler,
  but the measured worst calls leave a phone core little or no margin under 20 ms.
- Hand-written JNI: C glue compiled per ABI into the AAR.
- An AAR built by Gradle: its bytes would depend on unpinned Gradle plugins.
- A hand-written `.xcodeproj`: it cannot be built or checked in a Linux container.
- Committing the Gradle wrapper: copied code (D12).
- An x86_64 simulator slice: the ticket names arm64 slices only, and `macos-15` runners are
  Apple silicon.

## Not done yet

- The first slice shipped the two release assets, their checks and the docs. The second
  slice adds the Kotlin sample's JVM library (`bindings/kotlin-sample/lib`: the JNA
  binding, the link exercise, `ModemPump`, the 2 KB audio-deadline bench and their tests),
  `tools/ffi/install-gradle.sh`, the ci.yml step "Kotlin sample tests on the JVM (COP-171)"
  and a desktop bench row in the sample's README.
- Still missing: the Kotlin sample's Android app and its emulator job, the Swift sample
  (D8) and its simulator job.
- No phone has run the libraries or a sample (COP-340).
