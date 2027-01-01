"""Tests for tools/ffi/mobile.py and the mobile build scripts (COP-171).

Run: python3 -m unittest discover -s tools/ffi -v

The Mach-O and XCFramework tests build synthetic archives in Python, so they
run anywhere. `AndroidLib` links small fake libraries with the host `cc` and
runs on x86-64 Linux only. `AppleLibE2E` and `AndroidLibE2E` run real
cross builds of coppa-ffi and only run with COPPA_MOBILE_E2E=1 (the Android
one also needs ANDROID_NDK_ROOT).
"""

from __future__ import annotations

import hashlib
import os
import platform
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
HEADER = REPO_ROOT / "crates" / "coppa-ffi" / "coppa.h"
SMOKE = REPO_ROOT / "tools" / "release" / "smoke-linux.sh"
MOBILE = HERE / "mobile.py"
NDK_INSTALLER = HERE / "install-android-ndk.sh"
GRADLE_INSTALLER = HERE / "install-gradle.sh"
KOTLIN_SAMPLE = REPO_ROOT / "bindings" / "kotlin-sample"
PACKAGE_IOS = HERE / "package-ios.sh"
PACKAGE_ANDROID = HERE / "package-android.sh"

sys.path.insert(0, str(HERE))

import mobile  # noqa: E402

DECLARED = mobile.declared_functions(HEADER)


def run_mobile(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, str(MOBILE), *args], capture_output=True, text=True,
                          check=False)


def tmpdir(test: unittest.TestCase) -> Path:
    path = Path(tempfile.mkdtemp(prefix="coppa-mobile-"))
    test.addCleanup(shutil.rmtree, path)
    return path


def fake_zip(path: Path, executable: str) -> str:
    """Write a zip holding `executable` (mode 0755) and a LICENSE beside its
    top directory; return the zip's sha256."""
    with zipfile.ZipFile(path, "w") as z:
        info = zipfile.ZipInfo(executable)
        info.external_attr = 0o100755 << 16
        z.writestr(info, "#!/bin/sh\n")
        z.writestr(executable.split("/", 1)[0] + "/LICENSE", "fake\n")
    return hashlib.sha256(path.read_bytes()).hexdigest()


def repinned(script: Path, variable: str, sha256: str, tmp: Path) -> Path:
    """A copy of `script` in `tmp` whose `variable=` sha256 pin is `sha256`."""
    lines = script.read_text(encoding="utf-8").splitlines(keepends=True)
    pins = [i for i, line in enumerate(lines) if line.startswith(f"{variable}=")]
    assert len(pins) == 1, f"{script}: {len(pins)} lines start with {variable}="
    lines[pins[0]] = f"{variable}={sha256}\n"
    copy = tmp / script.name
    copy.write_text("".join(lines), encoding="utf-8")
    return copy


def install(script: Path, dest: Path, archive: Path) -> subprocess.CompletedProcess[str]:
    """Run an installer on a local archive with no terminal on stdin."""
    return subprocess.run(["bash", str(script), str(dest)], capture_output=True, text=True,
                          check=False, stdin=subprocess.DEVNULL,
                          env={**os.environ, "COPPA_INSTALL_ARCHIVE": str(archive)})


# ---------------------------------------------------------------- synthetic Mach-O


def macho(symbols: list[str], *, cputype: int = mobile.CPU_TYPE_ARM64,
          build: tuple[int, str] | None = None, min_iphoneos: str | None = None) -> bytes:
    """A minimal MH_OBJECT with one platform load command and an LC_SYMTAB of
    defined external section symbols."""
    commands = []
    if build is not None:
        platform_id, minos = build
        commands.append(struct.pack("<6I", mobile.LC_BUILD_VERSION, 24, platform_id,
                                    mobile.parse_version(minos), mobile.parse_version(minos), 0))
    if min_iphoneos is not None:
        version = mobile.parse_version(min_iphoneos)
        commands.append(struct.pack("<4I", mobile.LC_VERSION_MIN_IPHONEOS, 16, version, version))
    strtab = b"\0"
    entries = []
    for name in symbols:
        entries.append(struct.pack("<IBBHQ", len(strtab), mobile.N_SECT | mobile.N_EXT, 1, 0, 0))
        strtab += name.encode() + b"\0"
    # An undefined external and a local symbol, which the checker must ignore.
    for name, n_type in (("_memcpy", mobile.N_EXT), ("_coppa_local_helper", mobile.N_SECT)):
        entries.append(struct.pack("<IBBHQ", len(strtab), n_type, 0, 0, 0))
        strtab += name.encode() + b"\0"
    ncmds = len(commands) + 1
    sizeofcmds = sum(len(c) for c in commands) + 24
    symoff = 32 + sizeofcmds
    stroff = symoff + 16 * len(entries)
    commands.append(struct.pack("<6I", mobile.LC_SYMTAB, 24, symoff, len(entries), stroff,
                                len(strtab)))
    header = struct.pack("<8I", mobile.MH_MAGIC_64, cputype, 0, 1, ncmds, sizeofcmds, 0, 0)
    return header + b"".join(commands) + b"".join(entries) + strtab


def ar(members: list[tuple[str, bytes]]) -> bytes:
    """A BSD ar archive with a __.SYMDEF member first, as Apple's libtool writes."""
    out = b"!<arch>\n"
    for name, body in [("__.SYMDEF SORTED", b"\0" * 8), *members]:
        encoded = name.encode()
        pad = (-len(encoded)) % 8
        encoded += b"\0" * pad
        data = encoded + body
        header = (f"#1/{len(encoded):<13}".encode() + b"0".ljust(12) + b"0".ljust(6)
                  + b"0".ljust(6) + b"644".ljust(8) + str(len(data)).encode().ljust(10) + b"`\n")
        assert len(header) == 60
        out += header + data + (b"\n" if len(data) % 2 else b"")
    return out


def coppa_symbols(names: list[str] = DECLARED) -> list[str]:
    return [f"_{n}" for n in names]


def device_archive(symbols: list[str] | None = None, *, minos: str = "15.0",
                   cputype: int = mobile.CPU_TYPE_ARM64) -> bytes:
    """One object tagged LC_BUILD_VERSION ios, others LC_VERSION_MIN_IPHONEOS 10.0 (measured)."""
    syms = coppa_symbols() if symbols is None else symbols
    return ar([
        ("coppa_ffi-1.o", macho(syms, build=(mobile.PLATFORM_IOS, minos), cputype=cputype)),
        ("compiler_builtins-1.o", macho(["___udivti3"], min_iphoneos="10.0")),
        ("std-1.o", macho(["__ZN3std2io5stdio6_print17h0E"], min_iphoneos="10.0")),
    ])


def simulator_archive(symbols: list[str] | None = None, *, minos: str = "15.0") -> bytes:
    syms = coppa_symbols() if symbols is None else symbols
    return ar([
        ("coppa_ffi-1.o", macho(syms, build=(mobile.PLATFORM_IOSSIMULATOR, minos))),
        ("compiler_builtins-1.o", macho(["___udivti3"], build=(mobile.PLATFORM_IOSSIMULATOR, "14.0"))),
    ])


class HeaderDecls(unittest.TestCase):
    def test_declared_functions_match_the_awk_extractor(self) -> None:
        if not shutil.which("bash") or not shutil.which("awk"):
            self.skipTest("needs bash and awk")
        script = f'source <(sed -n "/^header_functions()/,/^}}/p" "{SMOKE}"); header_functions "{HEADER}"'
        out = subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=True)
        awk_names = out.stdout.split()
        self.assertEqual(len(awk_names), 36)
        self.assertEqual(DECLARED, awk_names)


class AppleLib(unittest.TestCase):
    def _check(self, data: bytes, platform_name: str, min_os: str = "15.0"):
        path = tmpdir(self) / "libcoppa_ffi.a"
        path.write_bytes(data)
        return run_mobile("check-apple-lib", "--platform", platform_name, "--min-os", min_os,
                          str(path))

    def test_accepts_device_and_simulator_archives(self) -> None:
        device = self._check(device_archive(), "ios")
        self.assertEqual(device.returncode, 0, device.stderr)
        self.assertIn("3 arm64 objects, platform ios, minimum OS 15.0, 36 exports match coppa.h",
                      device.stdout)
        sim = self._check(simulator_archive(), "ios-simulator")
        self.assertEqual(sim.returncode, 0, sim.stderr)
        self.assertIn("platform ios-simulator", sim.stdout)

    def test_rejects_wrong_platform(self) -> None:
        r = self._check(device_archive(), "ios-simulator")
        self.assertEqual(r.returncode, 1)
        self.assertIn("platform 2, expected 7 (ios-simulator)", r.stderr)
        r = self._check(simulator_archive(), "ios")
        self.assertEqual(r.returncode, 1)
        self.assertIn("platform 7, expected 2 (ios)", r.stderr)

    def test_rejects_newer_minimum_os(self) -> None:
        r = self._check(device_archive(minos="16.0"), "ios")
        self.assertEqual(r.returncode, 1)
        self.assertIn("minimum OS 16.0 is newer than 15.0", r.stderr)

    def test_rejects_other_architecture(self) -> None:
        r = self._check(device_archive(cputype=0x01000007), "ios")
        self.assertEqual(r.returncode, 1)
        self.assertIn("CPU type 0x1000007, expected arm64", r.stderr)

    def test_rejects_export_mismatch(self) -> None:
        missing = self._check(device_archive(coppa_symbols(DECLARED[1:])), "ios")
        self.assertEqual(missing.returncode, 1)
        self.assertIn(f"missing {DECLARED[0]}", missing.stderr)
        extra = self._check(device_archive(coppa_symbols() + ["_coppa_secret"]), "ios")
        self.assertEqual(extra.returncode, 1)
        self.assertIn("not declared in coppa.h: coppa_secret", extra.stderr)

    def test_rejects_an_archive_without_objects(self) -> None:
        r = self._check(ar([]), "ios")
        self.assertEqual(r.returncode, 1)
        self.assertIn("no Mach-O objects", r.stderr)
        r = self._check(b"not an archive", "ios")
        self.assertEqual(r.returncode, 1)
        self.assertIn("is not an ar archive", r.stderr)

    def test_bad_usage_exits_64(self) -> None:
        r = run_mobile("check-apple-lib", "--platform", "macos", "--min-os", "15.0", "x.a")
        self.assertEqual(r.returncode, 64)


# ---------------------------------------------------------------- Android (host cc)


def have_x86_64_cc() -> bool:
    return (sys.platform.startswith("linux") and platform.machine() == "x86_64"
            and shutil.which("cc") is not None)


@unittest.skipUnless(have_x86_64_cc(), "needs x86-64 Linux with cc")
class AndroidLib(unittest.TestCase):
    def _lib(self, *, names: list[str] = DECLARED, flags: tuple[str, ...] = (),
             soname: str | None = "libcoppa_ffi.so", page: int = 16384) -> Path:
        tmp = tmpdir(self)
        src = tmp / "fake.c"
        src.write_text("".join(f"void {n}(void) {{}}\n" for n in names), encoding="utf-8")
        out = tmp / "libcoppa_ffi.so"
        cmd = ["cc", "-shared", "-fPIC", "-nostdlib", f"-Wl,-z,max-page-size={page}",
               str(src), "-o", str(out), *flags]
        if soname is not None:
            cmd.append(f"-Wl,-soname,{soname}")
        subprocess.run(cmd, check=True, capture_output=True)
        return out

    def _check(self, lib: Path, abi: str = "x86_64"):
        return run_mobile("check-android-lib", "--abi", abi, str(lib))

    def test_accepts_a_matching_library(self) -> None:
        r = self._check(self._lib())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(
            r.stdout.strip(),
            "checked x86_64/libcoppa_ffi.so: x86-64, SONAME libcoppa_ffi.so, LOAD alignment 16384, "
            "NEEDED nothing, 36 exports match coppa.h",
        )

    def test_rejects_missing_or_wrong_soname(self) -> None:
        r = self._check(self._lib(soname=None))
        self.assertEqual(r.returncode, 1)
        self.assertIn("SONAME none, expected libcoppa_ffi.so", r.stderr)
        r = self._check(self._lib(soname="libcoppa_ffi.so.1"))
        self.assertEqual(r.returncode, 1)
        self.assertIn("SONAME libcoppa_ffi.so.1, expected libcoppa_ffi.so", r.stderr)

    def test_rejects_4k_alignment(self) -> None:
        r = self._check(self._lib(page=4096))
        self.assertEqual(r.returncode, 1)
        self.assertIn("PT_LOAD alignment 4096, expected at least 16384", r.stderr)

    def test_rejects_unexpected_needed(self) -> None:
        r = self._check(self._lib(flags=("-Wl,--no-as-needed", "-lc")))
        self.assertEqual(r.returncode, 1)
        self.assertIn("NEEDED libc.so.6 not in", r.stderr)

    def test_rejects_export_mismatch(self) -> None:
        r = self._check(self._lib(names=DECLARED[:-1]))
        self.assertEqual(r.returncode, 1)
        self.assertIn(f"missing {DECLARED[-1]}", r.stderr)
        r = self._check(self._lib(names=[*DECLARED, "coppa_secret"]))
        self.assertEqual(r.returncode, 1)
        self.assertIn("not declared in coppa.h: coppa_secret", r.stderr)

    def test_rejects_wrong_machine(self) -> None:
        r = self._check(self._lib(), abi="arm64-v8a")
        self.assertEqual(r.returncode, 1)
        self.assertIn("machine 62, expected 183 for arm64-v8a", r.stderr)


# ---------------------------------------------------------------- XCFramework


def xcframework_plist(**overrides: object) -> dict:
    libs = [
        {"LibraryIdentifier": "ios-arm64", "LibraryPath": "libcoppa_ffi.a",
         "HeadersPath": "Headers", "SupportedArchitectures": ["arm64"],
         "SupportedPlatform": "ios"},
        {"LibraryIdentifier": "ios-arm64-simulator", "LibraryPath": "libcoppa_ffi.a",
         "HeadersPath": "Headers", "SupportedArchitectures": ["arm64"],
         "SupportedPlatform": "ios", "SupportedPlatformVariant": "simulator"},
    ]
    info = {"AvailableLibraries": libs, "CFBundlePackageType": "XFWK",
            "XCFrameworkFormatVersion": "1.0"}
    info.update(overrides)
    return info


def make_xcframework(root: Path, info: dict | None = None) -> Path:
    fw = root / "CoppaFFI.xcframework"
    fw.mkdir()
    (fw / "Info.plist").write_bytes(plistlib.dumps(info or xcframework_plist()))
    for ident, data in (("ios-arm64", device_archive()),
                        ("ios-arm64-simulator", simulator_archive())):
        headers = fw / ident / "Headers" / "CoppaFFI"
        headers.mkdir(parents=True)
        shutil.copyfile(HEADER, headers / "coppa.h")
        (headers / "module.modulemap").write_text(mobile.MODULE_MAP, encoding="utf-8")
        (fw / ident / "libcoppa_ffi.a").write_bytes(data)
    return fw


class XCFramework(unittest.TestCase):
    def test_accepts_the_layout(self) -> None:
        fw = make_xcframework(tmpdir(self))
        r = run_mobile("check-xcframework", str(fw))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("ios-arm64, ios-arm64-simulator", r.stdout)
        self.assertEqual(mobile.MODULE_MAP,
                         'module CoppaFFI {\n    header "coppa.h"\n    export *\n}\n')

    def test_rejects_layout_and_content_drift(self) -> None:
        def drift_missing_slice(fw: Path) -> None:
            shutil.rmtree(fw / "ios-arm64-simulator")

        def drift_extra_slice(fw: Path) -> None:
            (fw / "ios-x86_64-simulator").mkdir()

        def drift_header(fw: Path) -> None:
            path = fw / "ios-arm64" / "Headers" / "CoppaFFI" / "coppa.h"
            data = bytearray(path.read_bytes())
            data[-2] ^= 1
            path.write_bytes(bytes(data))

        def drift_modulemap(fw: Path) -> None:
            path = fw / "ios-arm64-simulator" / "Headers" / "CoppaFFI" / "module.modulemap"
            path.write_text("module CoppaFFI {\n    umbrella header \"coppa.h\"\n}\n", encoding="utf-8")

        def drift_library_path(fw: Path) -> None:
            info = xcframework_plist()
            info["AvailableLibraries"][0]["LibraryPath"] = "libcoppa.a"
            (fw / "Info.plist").write_bytes(plistlib.dumps(info))

        def drift_architecture(fw: Path) -> None:
            info = xcframework_plist()
            info["AvailableLibraries"][1]["SupportedArchitectures"] = ["x86_64"]
            (fw / "Info.plist").write_bytes(plistlib.dumps(info))

        def drift_third_library(fw: Path) -> None:
            info = xcframework_plist()
            info["AvailableLibraries"].append(dict(info["AvailableLibraries"][1],
                                                   LibraryIdentifier="ios-x86_64-simulator"))
            (fw / "Info.plist").write_bytes(plistlib.dumps(info))

        def drift_swapped_archives(fw: Path) -> None:
            (fw / "ios-arm64" / "libcoppa_ffi.a").write_bytes(simulator_archive())

        cases = {
            "missing simulator slice": (drift_missing_slice, "holds"),
            "extra ios-x86_64-simulator slice": (drift_extra_slice, "holds"),
            "header differs by one byte": (drift_header, "coppa.h is missing or differs"),
            "different module map": (drift_modulemap, "module.modulemap is missing or differs"),
            "wrong LibraryPath": (drift_library_path, "LibraryPath is 'libcoppa.a'"),
            "Info.plist claims x86_64": (drift_architecture, "SupportedArchitectures"),
            "Info.plist lists a third library": (drift_third_library, "expected ['ios-arm64'"),
            "simulator archive in the device slice": (drift_swapped_archives, "expected 2 (ios)"),
        }
        for label, (drift, message) in cases.items():
            with self.subTest(case=label):
                fw = make_xcframework(tmpdir(self))
                drift(fw)
                r = run_mobile("check-xcframework", str(fw))
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn(message, r.stderr)


# ---------------------------------------------------------------- installers and scripts


class Installers(unittest.TestCase):
    def test_pins_match_the_plan(self) -> None:
        text = NDK_INSTALLER.read_text(encoding="utf-8")
        self.assertIn("NDK_VERSION=r30\n", text)
        self.assertIn(
            'NDK_URL="https://dl.google.com/android/repository/android-ndk-${NDK_VERSION}-linux.zip"',
            text)
        self.assertIn(
            "NDK_SHA256=753611f410d002cfcd3f3dc2ef49aad532089d3180b436c060a90bf0fcb64df2\n", text)

    @unittest.skipUnless(sys.platform.startswith("linux") and platform.machine() == "x86_64",
                         "the NDK installer runs on x86-64 Linux only")
    def test_wrong_checksum_stops_the_script(self) -> None:
        tmp = tmpdir(self)
        junk = tmp / "junk.zip"
        junk.write_bytes(b"not the NDK")
        dest = tmp / "dest"
        r = subprocess.run(["bash", str(NDK_INSTALLER), str(dest)], capture_output=True,
                           text=True, check=False,
                           env={**os.environ, "COPPA_INSTALL_ARCHIVE": str(junk)})
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn(
            "error: sha256 mismatch for https://dl.google.com/android/repository/android-ndk-r30-linux.zip",
            r.stderr)
        self.assertEqual(r.stdout, "")
        self.assertFalse(dest.exists() and any(dest.iterdir()))

    @unittest.skipUnless(sys.platform.startswith("linux") and platform.machine() == "x86_64",
                         "the NDK installer runs on x86-64 Linux only")
    def test_a_second_run_replaces_the_first(self) -> None:
        tmp = tmpdir(self)
        archive = tmp / "ndk.zip"
        clang = ("android-ndk-r30/toolchains/llvm/prebuilt/linux-x86_64/bin/"
                 "aarch64-linux-android24-clang")
        script = repinned(NDK_INSTALLER, "NDK_SHA256", fake_zip(archive, clang), tmp)
        dest = tmp / "dest"
        first = install(script, dest, archive)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(first.stdout, f"{dest}/android-ndk-r30\n")
        stale = dest / "android-ndk-r30" / "left-by-an-earlier-run"
        stale.write_text("old\n")
        second = install(script, dest, archive)
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertEqual(second.stdout, first.stdout)
        self.assertEqual(second.stderr, "")
        self.assertFalse(stale.exists(), "the second run kept a file the archive does not hold")


class GradleInstaller(unittest.TestCase):
    """tools/ffi/install-gradle.sh pins Gradle 9.7.1 by sha256 (AC12)."""

    def test_pins_match_the_plan(self) -> None:
        text = GRADLE_INSTALLER.read_text(encoding="utf-8")
        self.assertIn("GRADLE_VERSION=9.7.1\n", text)
        self.assertIn(
            'GRADLE_URL="https://services.gradle.org/distributions/gradle-${GRADLE_VERSION}-bin.zip"',
            text)
        self.assertIn(
            "GRADLE_SHA256=acd53f1edaf02f1a8ff99879f8a34b302661a057d9b063ae9e35b552f804d20a\n",
            text)

    def test_wrong_checksum_stops_the_script(self) -> None:
        tmp = tmpdir(self)
        junk = tmp / "junk.zip"
        junk.write_bytes(b"not gradle")
        dest = tmp / "dest"
        r = subprocess.run(["bash", str(GRADLE_INSTALLER), str(dest)], capture_output=True,
                           text=True, check=False,
                           env={**os.environ, "COPPA_INSTALL_ARCHIVE": str(junk)})
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn(
            "error: sha256 mismatch for https://services.gradle.org/distributions/gradle-9.7.1-bin.zip",
            r.stderr)
        self.assertEqual(r.stdout, "")
        self.assertFalse(dest.exists() and any(dest.iterdir()))

    def test_a_second_run_replaces_the_first(self) -> None:
        tmp = tmpdir(self)
        archive = tmp / "gradle.zip"
        script = repinned(GRADLE_INSTALLER, "GRADLE_SHA256",
                          fake_zip(archive, "gradle-9.7.1/bin/gradle"), tmp)
        dest = tmp / "dest"
        first = install(script, dest, archive)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(first.stdout, f"{dest}/gradle-9.7.1/bin\n")
        stale = dest / "gradle-9.7.1" / "left-by-an-earlier-run"
        stale.write_text("old\n")
        second = install(script, dest, archive)
        self.assertEqual(second.returncode, 0, second.stdout + second.stderr)
        self.assertEqual(second.stdout, first.stdout)
        self.assertEqual(second.stderr, "")
        self.assertFalse(stale.exists(), "the second run kept a file the archive does not hold")


class PackagingScripts(unittest.TestCase):
    def test_help_texts(self) -> None:
        for script, first in (
            (PACKAGE_IOS, "usage: tools/ffi/package-ios.sh [--target-dir DIR] [--out DIR] [--libs-only]"),
            (PACKAGE_ANDROID, "usage: tools/ffi/package-android.sh --ndk DIR [--target-dir DIR] [--stage DIR]"),
        ):
            with self.subTest(script=script.name):
                r = subprocess.run(["bash", str(script), "--help"], capture_output=True, text=True,
                                   check=False)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(r.stdout.splitlines()[0], first)
                self.assertIn("Needs the rustup targets", r.stdout)

    @unittest.skipIf(shutil.which("xcodebuild"), "this host has xcodebuild")
    def test_package_ios_needs_macos_without_libs_only(self) -> None:
        r = subprocess.run(["bash", str(PACKAGE_IOS)], capture_output=True, text=True, check=False)
        self.assertEqual(r.returncode, 2)
        self.assertIn(
            "error: assembling an XCFramework needs xcodebuild (macOS); run with --libs-only to "
            "build and check the libraries here", r.stderr)

    def test_package_android_needs_an_ndk(self) -> None:
        r = subprocess.run(["bash", str(PACKAGE_ANDROID)], capture_output=True, text=True,
                           check=False)
        self.assertEqual(r.returncode, 64)
        self.assertIn("error: --ndk is required", r.stderr)


# ---------------------------------------------------------------- documents


def read(rel: str) -> str:
    return (REPO_ROOT / rel).read_text(encoding="utf-8")


class SampleDocs(unittest.TestCase):
    """The documents describe the mobile libraries that shipped (COP-171)."""

    def test_docs_describe_mobile_libraries(self) -> None:
        embedding = read("docs/tutorials/embedding.md")
        self.assertIn("\n## Use the library on iOS and Android\n", embedding)
        self.assertLess(embedding.index("## Use the library on iOS and Android"),
                        embedding.index("## What the library does not do"))
        for phrase in ("coppa-ffi-<version>-ios.xcframework.zip",
                       "coppa-ffi-<version>-android.aar", "import CoppaFFI",
                       'abiFilters += listOf("arm64-v8a", "x86_64")'):
            self.assertIn(phrase, embedding)

        limitations = read("docs/LIMITATIONS.md")
        self.assertIn("\n## COP-171 mobile libraries\n", limitations)
        self.assertNotIn("C ABI packaging shipped for Linux only", limitations)
        self.assertNotIn("C library packaging covers Linux only", limitations)
        self.assertIn("COP-340", limitations.split("## COP-171 mobile libraries", 1)[1])

        releasing = read("docs/RELEASING.md")
        for phrase in ("`ios` (the iOS XCFramework, COP-171)", "uploads the ten archives",
                       "`release.py assets` lists all ten archives",
                       "`coppa-ffi-<version>-ios.xcframework.zip`",
                       "`coppa-ffi-<version>-android.aar`",
                       "| Android NDK r30 (linux-x86_64) | `tools/ffi/install-android-ndk.sh` |",
                       "### Mobile libraries"):
            self.assertIn(phrase, releasing)

        unreleased = read("CHANGELOG.md").split("## Unreleased: 0.21.0", 1)[1].split("\n## ", 1)[0]
        self.assertIn("- COP-171:", unreleased)
        self.assertTrue((REPO_ROOT / "docs/DECISIONS/2026-12-27-mobile-libraries-and-sample-hosts.md").is_file())
        decision = read("docs/DECISIONS/2026-12-27-mobile-libraries-and-sample-hosts.md")
        for n in range(1, 13):
            self.assertIn(f"**D{n}. ", decision)
        self.assertIn("| iOS and Android libraries |", read("README.md"))
        self.assertIn("#use-the-library-on-ios-and-android", read("crates/coppa-ffi/README.md"))
        self.assertTrue((REPO_ROOT / "wiki/pages/mobile-libraries.md").is_file())
        self.assertIn("(pages/mobile-libraries.md)", read("wiki/INDEX.md"))


# The bench line's fields, in order (plan Design section 7). Kotlin's
# BENCH_FIELDS must equal this list.
BENCH_FIELDS = [
    "platform", "device", "os", "cpu", "level", "bytes", "delivered", "intact", "paced",
    "callback_frames", "prefill_blocks", "callbacks", "callback_avg_us", "callback_worst_us",
    "late_callbacks", "dropped_callbacks", "worker_calls", "worker_avg_us", "worker_p99_us",
    "worker_worst_us", "worker_over_20ms", "clock_late_worst_us", "airtime_s", "verdict",
]
BENCH_PREFIX = "coppa-deadline-bench v1 "


def parse_bench_line(line: str) -> list[tuple[str, str]]:
    assert line.startswith(BENCH_PREFIX), line
    return [tuple(field.split("=", 1)) for field in line[len(BENCH_PREFIX):].split(" ")]


def kotlin_code_lines(source: str) -> list[str]:
    """The non-blank lines of Kotlin `source`, each without its `//` comment
    and indentation."""
    lines = (line.split("//", 1)[0].strip() for line in source.splitlines())
    return [line for line in lines if line]


class KotlinSampleDocs(unittest.TestCase):
    """The Kotlin sample's README records a passing paced run (COP-171, AC9 and AC10)."""

    def readme(self) -> str:
        return (KOTLIN_SAMPLE / "README.md").read_text(encoding="utf-8")

    def test_bench_fields_agree(self) -> None:
        source = (KOTLIN_SAMPLE / "lib/src/main/kotlin/io/github/hagaletechnologies/coppa/sample"
                  / "DeadlineBench.kt").read_text(encoding="utf-8")
        body = source.split("val BENCH_FIELDS: List<String> = listOf(", 1)[1].split(")", 1)[0]
        self.assertEqual(re.findall(r'"([a-z0-9_]+)"', body), BENCH_FIELDS)

    def test_readme_records_a_passing_desktop_run(self) -> None:
        section = self.readme().split("\n## Audio deadline\n", 1)[1].split("\n## ", 1)[0]
        lines = [l for l in section.splitlines() if l.startswith(BENCH_PREFIX)]
        self.assertEqual(len(lines), 1, "exactly one bench line")
        fields = parse_bench_line(lines[0])
        self.assertEqual([k for k, _ in fields], BENCH_FIELDS)
        values = dict(fields)
        self.assertEqual(values["platform"], "jvm")
        self.assertEqual(values["verdict"], "PASS")
        self.assertEqual(values["delivered"], "2048")
        self.assertEqual(values["intact"], "true")
        self.assertEqual(values["late_callbacks"], "0")
        self.assertEqual(values["dropped_callbacks"], "0")
        self.assertGreaterEqual(int(values["callbacks"]), 2000)
        rows = [l for l in section.splitlines() if l.startswith("| Desktop JVM, measured ")]
        self.assertEqual(len(rows), 1, "one Desktop JVM row")
        cells = [c.strip() for c in rows[0].strip("|").split("|")]
        self.assertEqual(cells[3], f"{values['callback_worst_us']} µs")
        self.assertEqual(cells[4], f"{values['late_callbacks']} / {values['dropped_callbacks']}")
        self.assertEqual(cells[5], f"{values['worker_worst_us']} µs")
        self.assertEqual(cells[6], values["worker_over_20ms"])
        self.assertEqual(cells[7], values["verdict"])

    def test_readme_names_the_phone_follow_up(self) -> None:
        self.assertIn("| Mid-range Android phone | Not measured yet (COP-340) |", self.readme())

    def test_readme_gives_the_desktop_command(self) -> None:
        self.assertIn(
            "gradle -p bindings/kotlin-sample/lib test -Pcoppa.bench=true -Pcoppa.requireDeadline=true",
            self.readme())

    def test_readme_example_sends_only_after_the_connected_event(self) -> None:
        section = self.readme().split("\n## Keeping coppa off the audio thread\n", 1)[1]
        block = section.split("```kotlin\n", 1)[1].split("\n```", 1)[0]
        lines = kotlin_code_lines(block)
        start = next(i for i, line in enumerate(lines) if line.startswith("pump.connect("))
        end = next(i for i, line in enumerate(lines) if line.startswith("caller.send("))
        excerpt = lines[start:end + 1]
        self.assertTrue(any("LinkEvent.Connected" in line for line in excerpt),
                        "the README sends before it waits for LinkEvent.Connected")
        test = (KOTLIN_SAMPLE / "lib/src/test/kotlin/io/github/hagaletechnologies/coppa/sample"
                / "ReadmeExampleTest.kt").read_text(encoding="utf-8")
        test_lines = kotlin_code_lines(test)
        self.assertTrue(
            any(test_lines[i:i + len(excerpt)] == excerpt for i in range(len(test_lines))),
            "ReadmeExampleTest.theReadmeOrderDelivers does not run the README's lines:\n"
            + "\n".join(excerpt))

    def test_readme_states_the_send_and_stop_rules(self) -> None:
        readme = " ".join(self.readme().split())
        self.assertIn("`send` needs a connected link.", readme)
        self.assertIn("`stop()` waits for the worker even if the calling thread is interrupted, "
                      "and leaves the interrupt set.", readme)

    def test_docs_record_the_cop342_fixes(self) -> None:
        limitations = (REPO_ROOT / "docs/LIMITATIONS.md").read_text(encoding="utf-8")
        section = limitations.split("\n## COP-171 mobile libraries\n", 1)[1].split("\n## ", 1)[0]
        self.assertIn("`AndroidApiTest`", section)
        changelog = (REPO_ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
        unreleased = [section for section in changelog.split("\n## ")
                      if section.startswith("Unreleased")]
        self.assertTrue(any("- COP-342:" in section for section in unreleased),
                        "no Unreleased section of CHANGELOG.md has a COP-342 entry")


# ---------------------------------------------------------------- end to end


def rustup_has(*targets: str) -> bool:
    if not shutil.which("rustup"):
        return False
    out = subprocess.run(["rustup", "target", "list", "--installed"], capture_output=True,
                         text=True, check=False)
    return out.returncode == 0 and set(targets) <= set(out.stdout.split())


E2E = os.environ.get("COPPA_MOBILE_E2E") == "1"


@unittest.skipUnless(E2E, "set COPPA_MOBILE_E2E=1 to cross-build coppa-ffi for iOS")
class AppleLibE2E(unittest.TestCase):
    def test_libs_only_build_passes_the_checks(self) -> None:
        if not rustup_has("aarch64-apple-ios", "aarch64-apple-ios-sim"):
            self.skipTest("needs the rustup targets aarch64-apple-ios and aarch64-apple-ios-sim")
        tmp = tmpdir(self)
        r = subprocess.run(["bash", str(PACKAGE_IOS), "--libs-only", "--target-dir",
                            str(tmp / "target"), "--out", str(tmp / "out")],
                           capture_output=True, text=True, check=False)
        self.assertEqual(r.returncode, 0, r.stderr[-4000:])
        self.assertIn("platform ios,", r.stdout)
        self.assertIn("platform ios-simulator,", r.stdout)
        self.assertEqual((tmp / "out" / "headers" / "CoppaFFI" / "coppa.h").read_bytes(),
                         HEADER.read_bytes())


@unittest.skipUnless(E2E, "set COPPA_MOBILE_E2E=1 to cross-build coppa-ffi for Android")
class AndroidLibE2E(unittest.TestCase):
    def test_ndk_build_passes_the_checks(self) -> None:
        ndk = os.environ.get("ANDROID_NDK_ROOT")
        if not ndk:
            self.skipTest("set ANDROID_NDK_ROOT to an NDK r30 root")
        if not rustup_has("aarch64-linux-android", "x86_64-linux-android"):
            self.skipTest("needs the rustup targets aarch64-linux-android and x86_64-linux-android")
        tmp = tmpdir(self)
        r = subprocess.run(["bash", str(PACKAGE_ANDROID), "--ndk", ndk, "--target-dir",
                            str(tmp / "target"), "--stage", str(tmp / "jni")],
                           capture_output=True, text=True, check=False)
        self.assertEqual(r.returncode, 0, r.stderr[-4000:])
        self.assertIn("checked arm64-v8a/libcoppa_ffi.so: AArch64", r.stdout)
        self.assertIn("checked x86_64/libcoppa_ffi.so: x86-64", r.stdout)
        self.assertEqual(sorted(p.relative_to(tmp / "jni").as_posix()
                                for p in (tmp / "jni").rglob("*.so")),
                         ["arm64-v8a/libcoppa_ffi.so", "x86_64/libcoppa_ffi.so"])


if __name__ == "__main__":
    unittest.main()
