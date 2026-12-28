coppa {version} is a pre-1.0 release. It is simulation-validated only: there has
been no over-the-air validation yet (COP-20 tracks the first on-air result).
Expect the wire format, the host APIs and the configuration file to change
between releases. Read the change list in docs/SPEC.md before you mix versions
on one link. Known gaps are listed in docs/LIMITATIONS.md.

## Downloads

| Platform | File |
|---|---|
| Linux x86-64, glibc 2.31 or later | `coppa-{version}-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64, e.g. Raspberry Pi 3/4/5 on a 64-bit OS | `coppa-{version}-aarch64-unknown-linux-gnu.tar.gz` |
| Linux armv7, e.g. Raspberry Pi 2/3/4 on a 32-bit OS | `coppa-{version}-armv7-unknown-linux-gnueabihf.tar.gz` |
| Windows 10 or later, x86-64 | `coppa-{version}-x86_64-pc-windows-msvc.zip` |
| macOS 11 or later, Apple silicon and Intel | `coppa-{version}-universal-apple-darwin.tar.gz` |
| C library for Linux x86-64 (header, shared and static library, pkg-config file) | `coppa-dev-{version}-x86_64-unknown-linux-gnu.tar.gz` |
| C library for Linux arm64 | `coppa-dev-{version}-aarch64-unknown-linux-gnu.tar.gz` |
| C library for Linux armv7 | `coppa-dev-{version}-armv7-unknown-linux-gnueabihf.tar.gz` |
| iOS library (XCFramework: arm64 device and arm64 simulator, iOS 15 or later) | `coppa-ffi-{version}-ios.xcframework.zip` |
| Android library (AAR: arm64-v8a and x86_64, Android 7.0, API 24, or later) | `coppa-ffi-{version}-android.aar` |

The first five archives hold `coppa` (the CLI) and `coppad` (the daemon). `coppad` is built with
cpal-backend, websocket, serial-ptt, gpio-ptt, kiss-tnc, ardop, mdns and tci; `coppa`
with cpal-backend and kiss-tnc. GPIO PTT works on Linux only. The Linux binaries
need `libasound.so.2` (package `libasound2`, or `libasound2t64` on newer
distributions). They do not run on ARMv6 boards (Raspberry Pi 1, Zero, Zero W).

Each `coppa-dev-` archive holds `coppa.h`, `libcoppa_ffi` (shared, SONAME `libcoppa_ffi.so.1`, and static) and `lib/pkgconfig/coppa.pc`; point `PKG_CONFIG_PATH` at that directory. See docs/tutorials/embedding.md.

The two `coppa-ffi-` files hold the same C library for phone apps: static for iOS, shared for Android. The XCFramework's module is `CoppaFFI` (`import CoppaFFI`); the AAR carries `jni/<abi>/libcoppa_ffi.so` and no Java classes. docs/tutorials/embedding.md describes the C API.

Check a download:

```
sha256sum --ignore-missing -c SHA256SUMS
gh attestation verify coppa-{version}-aarch64-unknown-linux-gnu.tar.gz --repo HagaleTechnologies/coppa
```

Install with cargo-binstall. The crates are not on crates.io, so name the version:

```
cargo binstall --git https://github.com/HagaleTechnologies/coppa coppa-cli@{version}
cargo binstall --git https://github.com/HagaleTechnologies/coppa coppa-daemon@{version}
```

The macOS and Windows binaries are not signed. If macOS refuses to open a binary
you downloaded with a browser, run: `xattr -d com.apple.quarantine coppa coppad`.
Windows may show a SmartScreen warning.

Install guides: README "Install" and docs/tutorials/raspberry-pi-install.md.
