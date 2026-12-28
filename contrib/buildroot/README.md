# Buildroot package for coppa (X6100 image)

`package/coppa/` is a [Buildroot](https://buildroot.org/) package that puts
`coppad` and `coppa` from the project's prebuilt armv7 release into an image,
with a BusyBox init script that starts `coppad` at boot. It was written for
the X6100 image built by
[OpenX6100/AetherX6100Buildroot](https://github.com/OpenX6100/AetherX6100Buildroot)
(COP-176); the user guide is [`docs/tutorials/x6100.md`](../../docs/tutorials/x6100.md).

The package **has not been built in a Buildroot tree** or run on a radio. Its
`.mk` file and `Config.in` are checked by `tools/release/test_release.py`
(`BuildrootPackage`), and the init script by
`crates/coppa-daemon/tests/image_packages.rs`.

| File | Installed as | What it does |
|------|--------------|--------------|
| `package/coppa/Config.in` | (menuconfig) | `BR2_PACKAGE_COPPA`: needs an ARM hard-float glibc toolchain, selects alsa-lib. |
| `package/coppa/coppa.mk` | (build) | Downloads `coppa-<version>-armv7-unknown-linux-gnueabihf.tar.gz` from the GitHub release and installs the two binaries. |
| `package/coppa/coppad.toml.default` | `/usr/share/coppa/coppad.toml.default` | The X6100 default config: the image's `mixcapture` and `mixplayback` ALSA PCMs, PTT `none` (receive only), the dashboard on port 8400. |
| `package/coppa/S97coppad` | `/etc/init.d/S97coppad` | Creates `/mnt/coppa/coppad.toml` with a fresh token on first boot, then starts `coppad` through `start-stop-daemon`. Logs to `/var/log/coppad.log`. |

Why a prebuilt binary: Buildroot 2023.02, which the X6100 tree pins, carries
Rust 1.67.1, below coppa's minimum of 1.85. The release binary needs glibc
2.31 or later and `libasound.so.2`; the X6100 image has glibc 2.36 and
alsa-lib.

## Adding it to a `BR2_EXTERNAL` tree

1. Copy the package directory into the tree. For the X6100 tree:

   ```sh
   cp -r contrib/buildroot/package/coppa <tree>/br2_external/package/coppa
   ```

2. Source it from the tree's `Config.in` (for the X6100 tree,
   `br2_external/Config.in`):

   ```text
   source "$BR2_EXTERNAL_X6100_PATH/package/coppa/Config.in"
   ```

   Use the `BR2_EXTERNAL_<NAME>_PATH` variable the tree's `external.desc`
   defines, and include `coppa.mk` the way the tree's other packages are
   included (most trees already glob `package/*/*.mk` from `external.mk`).

3. Generate `coppa.hash` from the published release archive. Buildroot refuses
   to build a package whose download does not match its hash file, and the
   hash exists only once the release does:

   ```sh
   v=0.13.0; t=armv7-unknown-linux-gnueabihf
   curl -fLO https://github.com/HagaleTechnologies/coppa/releases/download/v$v/coppa-$v-$t.tar.gz
   python3 tools/release/release.py buildroot-hash --archive coppa-$v-$t.tar.gz \
       > <tree>/br2_external/package/coppa/coppa.hash
   ```

   The file lists the archive's sha256 and the sha256 of `LICENSE-MIT`,
   `LICENSE-APACHE` and `THIRD-PARTY-LICENSES.txt` read from inside it, which
   Buildroot's `legal-info` checks.

4. Enable the package with `make menuconfig` (External options, `coppa`) or by
   adding `BR2_PACKAGE_COPPA=y` to the defconfig, then build the image.

## Updating to a new release

Change `COPPA_VERSION` in `coppa.mk` and regenerate `coppa.hash` with step 3.
`docs/RELEASING.md` step 2 lists `coppa.mk` among the files a release updates.
