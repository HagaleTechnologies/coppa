# coppa-ffi

C FFI bindings (cdylib + staticlib) with streaming decode API.

Part of [coppa](https://github.com/HagaleTechnologies/coppa), an OFDM HF modem
reference implementation. Depends on coppa-engine; no other coppa crate depends on it.

## Use

Not on crates.io. Depend on it from git; see the
[embedding guide](https://github.com/HagaleTechnologies/coppa/blob/main/docs/tutorials/embedding.md).
API docs: `cargo doc -p coppa-ffi --open`.
C and C++ programs on Linux can install the library with `tools/ffi/install.sh` (SONAME `libcoppa_ffi.so.1`, `coppa.pc` for pkg-config) or download a `coppa-dev-<version>-<target>.tar.gz` developer archive from a release; see
[Use the C library from C or C++](https://github.com/HagaleTechnologies/coppa/blob/main/docs/tutorials/embedding.md#use-the-c-library-from-c-or-c).
iOS and Android apps can take the same library from a release as `coppa-ffi-<version>-ios.xcframework.zip` or `coppa-ffi-<version>-android.aar`; see
[Use the library on iOS and Android](https://github.com/HagaleTechnologies/coppa/blob/main/docs/tutorials/embedding.md#use-the-library-on-ios-and-android).
The Kotlin sample in [`bindings/kotlin-sample`](https://github.com/HagaleTechnologies/coppa/tree/main/bindings/kotlin-sample) shows a JNA binding and keeps coppa off the audio thread.

## Versions

Four independent numbers, none needing a handle: `coppa_version()` (crate
semver), `coppa_air_protocol_version()` (on-air protocol, `docs/SPEC.md`
§0.3), `coppa_host_api_version()` (host API, `docs/HOST-API.md`) and
`coppa_abi_version()` (C ABI, `(MAJOR << 16) | MINOR`). The two middle ones
need C ABI 1.1. Within one ABI major, existing functions, struct layouts and
constants do not change.

## Limits

Known gaps are listed in
[docs/LIMITATIONS.md](https://github.com/HagaleTechnologies/coppa/blob/main/docs/LIMITATIONS.md).

## License

MIT OR Apache-2.0.
