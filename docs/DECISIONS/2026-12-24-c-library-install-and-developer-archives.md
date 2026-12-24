# C library install and Linux developer archives: SONAME at install time, `coppa.pc`, `coppa-dev-` archives

Recorded by COP-277 on 2026-12-24. Answers the packaging gap that
[2026-11-03-c-abi-versioning.md](2026-11-03-c-abi-versioning.md) left open: no Linux SONAME,
no `coppa.pc` and no library in the release archives.

## Context

The C interface has its own ABI version and a CI compatibility check (COP-139, COP-178), but
the only way to use `libcoppa_ffi` was to build it in a checkout and point the compiler at
`target/`. A SONAME set in `build.rs` breaks every program linked with
`-Ltarget/debug -lcoppa_ffi`, because cargo writes only `libcoppa_ffi.so` (measured in
COP-139). The release archives held only `coppa` and `coppad`. Embedding under a permissive
licence is coppa's main reason to exist, and Codec2, which FreeDV and FreeDATA use, installs as
a normal shared library with a pkg-config file.

## Decision

1. **The SONAME is a link argument at install time; `build.rs` is untouched.**
   `tools/ffi/install.sh` runs
   `<cargo> rustc --locked -p coppa-ffi --release --lib --target-dir <dir> [--target T] -- -C link-arg=-Wl,-soname,libcoppa_ffi.so.<MAJOR> --print native-static-libs`.
   It builds into its own target directory (default `target/ffi-install`) and refuses the
   repository's `target/`, so the in-tree library, the getting-started tutorial and the CI C
   steps keep working. It reads `COPPA_ABI_VERSION_MAJOR` from `coppa.h`, so there is no
   second constant, and checks the built library's SONAME with `readelf -d`.
2. **File names and layout.** The real file is `lib/libcoppa_ffi.so.<MAJOR>.<MINOR>`, with
   the links `libcoppa_ffi.so.<MAJOR>` and `libcoppa_ffi.so`. The static library is
   `lib/libcoppa_ffi.a`, the header `include/coppa/coppa.h` and the pkg-config file
   `lib/pkgconfig/coppa.pc`, generated from `tools/ffi/coppa.pc.in`. Both version numbers
   come from the header, and `Version` is the crate version from `[workspace.package]`.
   `lib` is fixed: there is no `lib64` or multiarch option.
3. **`Libs.private` is rustc's `native-static-libs` line, verbatim.** The script parses it
   from the build's `note: native-static-libs:` line, which cargo replays on a no-op rebuild.
   It is `-lgcc_s -lutil -lrt -lpthread -lm -ldl -lc` on all three Linux targets today.
4. **The release job runs the same script.** Each Linux job runs
   `tools/ffi/install.sh --relocatable --cargo cargo-zigbuild --target "$TARGET.2.31"`, so the
   SONAME flag and the `Libs.private` parsing live in one place and the library keeps the
   glibc 2.31 floor. `smoke-linux.sh inspect-lib` and `run-lib` check and run it.
   `release.py package-dev` checks the staged tree and packs it. It stays standard-library-only
   and calls no shell script.
5. **The developer archive holds exactly the install tree, both licences and the notices.**
   That is the header, the three library names, the static library, `coppa.pc` (with
   `prefix=${pcfiledir}/../..`), `LICENSE-APACHE`, `LICENSE-MIT` and
   `THIRD-PARTY-LICENSES.txt`, under one top directory `coppa-dev-<version>-<target>/`.
   Symlinks are tar symlink entries with relative names. There is no README: the release
   notes and the embedding guide explain use.
6. **The developer archives are published.** The ticket's goal is linking without building
   Rust, which needs a download. All three `coppa-dev-<version>-<target>.tar.gz` archives join
   the GitHub Release, which grows from five to eight archives. `release.py assets` is the one
   list `publish` checks. This adds three names to the asset contract in
   [RELEASING.md](../RELEASING.md); cargo-binstall does not read them.
7. **Static links name the archive with `-l:libcoppa_ffi.a`.** With both libraries in one
   prefix, `-lcoppa_ffi` always takes the shared library, even with `pkg-config --static`
   (measured). The embedding guide replaces `-lcoppa_ffi` with `-l:libcoppa_ffi.a` in the
   `pkg-config --static --libs coppa` output. That works with GNU ld, gold, lld and zig's
   linker.

No crate, air-protocol, host-API or C ABI version changes.

## Not done

The gaps are in the "C library packaging covers Linux only (COP-277)" bullet at the end of
[docs/LIMITATIONS.md](../LIMITATIONS.md): no macOS or Windows install path or archive, ARM
libraries run only under qemu-user, `cc -static` needs `-lgcc_s` dropped, no rpath or
`ldconfig`, no `lib64` or multiarch option, and no test of the Python binding against an
installed library.

## Upkeep

- An ABI major bump changes the SONAME by itself: `install.sh` and `smoke-linux.sh
  inspect-lib` both read the major from `coppa.h`, and the release check needs no edit.
- A new Linux release target joins `LINUX_TARGETS` in `tools/release/release.py`, which
  adds its developer archive to `release.py assets`.
- Raising the glibc floor changes the `.2.31` suffix on the `install.sh` line in
  `release.yml` too; see [RELEASING.md](../RELEASING.md).
