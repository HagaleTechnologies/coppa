"""Tests for the COP-47 release tooling.

Run: python3 -m unittest discover -s tools/release -v
"""

from __future__ import annotations

import hashlib
import io
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import release  # noqa: E402

SCRIPT = HERE / "release.py"
REPO_ROOT = release.REPO_ROOT
WORKFLOW = REPO_ROOT / ".github" / "workflows" / "release.yml"
INSTALL_SH = REPO_ROOT / "tools" / "ffi" / "install.sh"
HEADER = REPO_ROOT / "crates" / "coppa-ffi" / "coppa.h"

# The developer-archive tests (COP-277) build a fake libcoppa_ffi with the
# host toolchain and stage it with tools/ffi/install.sh --lib-dir.
HAVE_ELF_TOOLS = sys.platform.startswith("linux") and all(
    shutil.which(tool) for tool in ("cc", "ar", "readelf")
)

# Daemon features the release deliberately leaves out. Empty today: every
# feature coppad declares ships (decision D4 in
# docs/DECISIONS/2026-11-09-release-binaries-and-versioning.md). A new daemon
# feature makes test_release_workflow_features_match_daemon fail until someone
# adds it to RELEASE_FEATURES in release.yml or lists it here with a reason.
EXCLUDED_DAEMON_FEATURES: set[str] = set()


def run(*args: str, cwd: Path | None = None, env: dict[str, str] | None = None):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        capture_output=True,
        text=True,
        cwd=cwd,
        env=env,
        check=False,
    )


def write_manifest(path: Path, workspace: str, package: str) -> Path:
    path.write_text(
        f'[workspace.package]\nversion = "{workspace}"\n\n'
        f'[package]\nname = "coppa"\nversion = "{package}"\n',
        encoding="utf-8",
    )
    return path


GIT_ENV = {
    **os.environ,
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@example.invalid",
    "GIT_CONFIG_NOSYSTEM": "1",
}


def git(repo: Path, *args: str) -> str:
    out = subprocess.run(
        ["git", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        env=GIT_ENV,
        check=True,
    )
    return out.stdout.strip()


class VersionAndTag(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def test_version_prints_cargo_toml_version(self) -> None:
        cargo = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        expected = cargo["workspace"]["package"]["version"]
        r = run("version")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), expected)

    def test_version_rejects_disagreeing_manifests(self) -> None:
        m = write_manifest(self.tmp / "Cargo.toml", "0.11.0", "0.12.0")
        r = run("version", "--manifest", str(m))
        self.assertEqual(r.returncode, 1)
        self.assertIn("0.11.0", r.stderr)
        self.assertIn("0.12.0", r.stderr)

    def test_tag_must_match_version(self) -> None:
        m = write_manifest(self.tmp / "Cargo.toml", "0.11.0", "0.11.0")
        r = run("version", "--manifest", str(m), "--tag", "v0.11.1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("tag v0.11.1 does not match Cargo.toml version 0.11.0", r.stderr)
        ok = run("version", "--manifest", str(m), "--tag", "v0.11.0")
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertEqual(ok.stdout.strip(), "0.11.0")

    def test_tag_must_be_pre_1_0(self) -> None:
        m = write_manifest(self.tmp / "Cargo.toml", "1.0.0", "1.0.0")
        r = run("version", "--manifest", str(m), "--tag", "v1.0.0")
        self.assertEqual(r.returncode, 1)
        self.assertIn("coppa stays pre-1.0", r.stderr)

    def test_tag_needs_v_prefix_and_three_numbers(self) -> None:
        m = write_manifest(self.tmp / "Cargo.toml", "0.11.0", "0.11.0")
        for tag in ("0.11.0", "v0.11", "v0.11.0-rc.1", "v0.011.0"):
            with self.subTest(tag=tag):
                r = run("version", "--manifest", str(m), "--tag", tag)
                self.assertEqual(r.returncode, 1)
                self.assertIn("v0.MINOR.PATCH", r.stderr)

    def _repo(self) -> Path:
        repo = self.tmp / "repo"
        repo.mkdir()
        git(repo, "init", "-q", "-b", "main")
        write_manifest(repo / "Cargo.toml", "0.11.0", "0.11.0")
        git(repo, "add", "Cargo.toml")
        git(repo, "commit", "-q", "-m", "release 0.11.0")
        return repo

    def test_tag_on_main_passes(self) -> None:
        repo = self._repo()
        git(repo, "tag", "-a", "v0.11.0", "-m", "coppa 0.11.0")
        r = run("version", "--manifest", str(repo / "Cargo.toml"), "--tag", "v0.11.0",
                "--require-on-main", "main")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.strip(), "0.11.0")

    def test_tag_off_main_fails(self) -> None:
        repo = self._repo()
        git(repo, "checkout", "-q", "-b", "side")
        (repo / "side.txt").write_text("side\n", encoding="utf-8")
        git(repo, "add", "side.txt")
        git(repo, "commit", "-q", "-m", "side commit")
        git(repo, "tag", "-a", "v0.11.0", "-m", "coppa 0.11.0")
        git(repo, "checkout", "-q", "main")
        r = run("version", "--manifest", str(repo / "Cargo.toml"), "--tag", "v0.11.0",
                "--require-on-main", "main")
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("not on main", r.stderr)

    def test_missing_main_ref_cannot_judge(self) -> None:
        repo = self._repo()
        git(repo, "tag", "-a", "v0.11.0", "-m", "coppa 0.11.0")
        r = run("version", "--manifest", str(repo / "Cargo.toml"), "--tag", "v0.11.0",
                "--require-on-main", "origin/main")
        self.assertEqual(r.returncode, 2, r.stderr)
        self.assertIn("cannot judge", r.stderr)

    def test_annotated_and_lightweight_tags_both_peel(self) -> None:
        for annotated in (True, False):
            with self.subTest(annotated=annotated):
                repo = self._repo()
                if annotated:
                    git(repo, "tag", "-a", "v0.11.0", "-m", "coppa 0.11.0")
                else:
                    git(repo, "tag", "v0.11.0")
                r = run("version", "--manifest", str(repo / "Cargo.toml"), "--tag", "v0.11.0",
                        "--require-on-main", "main")
                self.assertEqual(r.returncode, 0, r.stderr)
                shutil.rmtree(repo)


class AssetNames(unittest.TestCase):
    def test_asset_names_for_all_five_targets(self) -> None:
        expected = {
            "x86_64-unknown-linux-gnu": "coppa-0.11.0-x86_64-unknown-linux-gnu.tar.gz",
            "aarch64-unknown-linux-gnu": "coppa-0.11.0-aarch64-unknown-linux-gnu.tar.gz",
            "armv7-unknown-linux-gnueabihf": "coppa-0.11.0-armv7-unknown-linux-gnueabihf.tar.gz",
            "x86_64-pc-windows-msvc": "coppa-0.11.0-x86_64-pc-windows-msvc.zip",
            "universal-apple-darwin": "coppa-0.11.0-universal-apple-darwin.tar.gz",
        }
        self.assertEqual(set(release.TARGETS), set(expected))
        for target, name in expected.items():
            with self.subTest(target=target):
                self.assertEqual(release.asset_name("0.11.0", target), name)
                r = run("asset-name", "--version", "0.11.0", "--target", target)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(r.stdout.strip(), name)
        bad = run("asset-name", "--version", "0.11.0", "--target", "x86_64-unknown-linux-musl")
        self.assertEqual(bad.returncode, 1)

    def test_dev_asset_names_linux_only(self) -> None:
        expected = {
            "x86_64-unknown-linux-gnu": "coppa-dev-0.11.0-x86_64-unknown-linux-gnu.tar.gz",
            "aarch64-unknown-linux-gnu": "coppa-dev-0.11.0-aarch64-unknown-linux-gnu.tar.gz",
            "armv7-unknown-linux-gnueabihf": "coppa-dev-0.11.0-armv7-unknown-linux-gnueabihf.tar.gz",
        }
        self.assertEqual(set(release.LINUX_TARGETS), set(expected))
        self.assertEqual(set(release.DEB_ARCH), set(release.LINUX_TARGETS))
        for target, name in expected.items():
            with self.subTest(target=target):
                self.assertEqual(release.dev_asset_name("0.11.0", target), name)
                r = run("asset-name", "--version", "0.11.0", "--target", target, "--dev")
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(r.stdout.strip(), name)
        for target in ("x86_64-pc-windows-msvc", "universal-apple-darwin"):
            with self.subTest(target=target):
                r = run("asset-name", "--version", "0.11.0", "--target", target, "--dev")
                self.assertEqual(r.returncode, 1)
                self.assertEqual(r.stdout, "")
                self.assertIn(
                    "developer archives are built for Linux targets only: x86_64-unknown-linux-gnu, "
                    "aarch64-unknown-linux-gnu, armv7-unknown-linux-gnueabihf",
                    r.stderr,
                )

    def test_mobile_asset_names(self) -> None:
        for platform_name, name in (("ios", "coppa-ffi-0.21.0-ios.xcframework.zip"),
                                    ("android", "coppa-ffi-0.21.0-android.aar")):
            with self.subTest(platform=platform_name):
                self.assertEqual(release.mobile_asset_name("0.21.0", platform_name), name)
                r = run("asset-name", "--version", "0.21.0", "--mobile", platform_name)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(r.stdout.strip(), name)
        cases = (
            (("--mobile", "windows"), "error: mobile assets are built for: android, ios"),
            (("--mobile", "ios", "--target", "x86_64-unknown-linux-gnu"),
             "error: use --mobile without --target or --dev"),
            (("--mobile", "android", "--dev"), "error: use --mobile without --target or --dev"),
            ((), "error: asset-name needs --target or --mobile"),
        )
        for extra, message in cases:
            with self.subTest(args=extra):
                r = run("asset-name", "--version", "0.21.0", *extra)
                self.assertEqual(r.returncode, 1)
                self.assertEqual(r.stdout, "")
                self.assertIn(message, r.stderr)

    def test_assets_lists_all_ten(self) -> None:
        r = run("assets", "--version", "0.18.0")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(
            r.stdout.splitlines(),
            [
                "coppa-0.18.0-aarch64-unknown-linux-gnu.tar.gz",
                "coppa-0.18.0-armv7-unknown-linux-gnueabihf.tar.gz",
                "coppa-0.18.0-universal-apple-darwin.tar.gz",
                "coppa-0.18.0-x86_64-pc-windows-msvc.zip",
                "coppa-0.18.0-x86_64-unknown-linux-gnu.tar.gz",
                "coppa-dev-0.18.0-aarch64-unknown-linux-gnu.tar.gz",
                "coppa-dev-0.18.0-armv7-unknown-linux-gnueabihf.tar.gz",
                "coppa-dev-0.18.0-x86_64-unknown-linux-gnu.tar.gz",
                "coppa-ffi-0.18.0-android.aar",
                "coppa-ffi-0.18.0-ios.xcframework.zip",
            ],
        )
        bad = run("assets", "--version", "0.18")
        self.assertEqual(bad.returncode, 1)


# The Design section 2 listing in the COP-47 plan, below the top directory.
UNIX_LAYOUT = [
    "coppa",
    "coppad",
    "README.md",
    "LICENSE-APACHE",
    "LICENSE-MIT",
    "THIRD-PARTY-LICENSES.txt",
    "coppad.toml.example",
    "contrib/README.md",
    "contrib/coppad.service",
    "contrib/coppad@.service",
    "contrib/io.github.hagaletechnologies.coppad.plist",
]

# COP-176: the DigiPi package every Linux archive also carries, with its mode.
DIGIPI_LAYOUT = {
    "contrib/digipi/README.md": 0o644,
    "contrib/digipi/coppa.service": 0o644,
    "contrib/digipi/coppa.sh": 0o755,
    "contrib/digipi/coppad.toml.template": 0o644,
    "contrib/digipi/install.sh": 0o755,
}
LINUX_LAYOUT = UNIX_LAYOUT + list(DIGIPI_LAYOUT)


class Packaging(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.bins = self.tmp / "bin"
        self.bins.mkdir()
        self.notices = self.tmp / "notices.txt"
        self.notices.write_text("third-party notices\n", encoding="utf-8")

    def _fake_bins(self, ext: str = "") -> None:
        for b in ("coppa", "coppad"):
            (self.bins / f"{b}{ext}").write_bytes(f"fake {b}\n".encode())

    def _package(self, target: str, out: Path, env: dict[str, str] | None = None):
        return run("package", "--version", "0.11.0", "--target", target, "--bin-dir",
                   str(self.bins), "--notices", str(self.notices), "--out", str(out), env=env)

    def test_package_tar_layout_and_modes(self) -> None:
        self._fake_bins()
        target = "aarch64-unknown-linux-gnu"
        r = self._package(target, self.tmp / "dist")
        self.assertEqual(r.returncode, 0, r.stderr)
        path = self.tmp / "dist" / "coppa-0.11.0-aarch64-unknown-linux-gnu.tar.gz"
        self.assertTrue(path.is_file())
        root = "coppa-0.11.0-aarch64-unknown-linux-gnu"
        with tarfile.open(path) as tar:
            members = tar.getmembers()
            names = [m.name for m in members]
            # tarfile drops the trailing slash it writes on directory names.
            self.assertEqual(names[0].rstrip("/"), root)
            self.assertTrue(members[0].isdir())
            files = {m.name[len(root) + 1:]: m for m in members[1:]}
            self.assertEqual(sorted(files), sorted(LINUX_LAYOUT))
            self.assertTrue(all(n == root or n.startswith(f"{root}/") for n in names))
            for name, m in files.items():
                with self.subTest(name=name):
                    self.assertTrue(m.isfile())
                    executable = name in ("coppa", "coppad") or DIGIPI_LAYOUT.get(name) == 0o755
                    self.assertEqual(m.mode, 0o755 if executable else 0o644)
                    self.assertEqual((m.uid, m.gid, m.uname, m.gname), (0, 0, "", ""))
            self.assertEqual(tar.extractfile(f"{root}/coppad").read(), b"fake coppad\n")
            self.assertEqual(
                tar.extractfile(f"{root}/THIRD-PARTY-LICENSES.txt").read(),
                b"third-party notices\n",
            )
            self.assertEqual(
                tar.extractfile(f"{root}/README.md").read(),
                (REPO_ROOT / "README.md").read_bytes(),
            )

    def test_package_zip_layout_for_windows(self) -> None:
        self._fake_bins(".exe")
        r = self._package("x86_64-pc-windows-msvc", self.tmp / "dist")
        self.assertEqual(r.returncode, 0, r.stderr)
        path = self.tmp / "dist" / "coppa-0.11.0-x86_64-pc-windows-msvc.zip"
        root = "coppa-0.11.0-x86_64-pc-windows-msvc"
        expected = [n + ".exe" if n in ("coppa", "coppad") else n for n in UNIX_LAYOUT]
        with zipfile.ZipFile(path) as zf:
            names = zf.namelist()
            self.assertEqual(names[0], f"{root}/")
            self.assertEqual(sorted(n[len(root) + 1:] for n in names[1:]), sorted(expected))
            self.assertEqual(zf.read(f"{root}/coppa.exe"), b"fake coppa\n")
            self.assertEqual((zf.getinfo(f"{root}/coppad.exe").external_attr >> 16) & 0o777, 0o755)
            self.assertEqual((zf.getinfo(f"{root}/README.md").external_attr >> 16) & 0o777, 0o644)

    def test_linux_archives_carry_the_digipi_files(self) -> None:
        # COP-176: each Linux archive carries contrib/digipi/ with the two
        # scripts executable, byte for byte the repository's files; the
        # Windows and macOS archives do not carry it.
        for target in release.LINUX_TARGETS:
            with self.subTest(target=target):
                self._fake_bins()
                r = self._package(target, self.tmp / f"dist-{target}")
                self.assertEqual(r.returncode, 0, r.stderr)
                root = release.top_dir("0.11.0", target)
                path = self.tmp / f"dist-{target}" / release.asset_name("0.11.0", target)
                with tarfile.open(path) as tar:
                    for rel, mode in DIGIPI_LAYOUT.items():
                        m = tar.getmember(f"{root}/{rel}")
                        self.assertTrue(m.isfile(), rel)
                        self.assertEqual(m.mode, mode, rel)
                        self.assertEqual(
                            tar.extractfile(m).read(), (REPO_ROOT / rel).read_bytes(), rel
                        )
        self._fake_bins(".exe")
        r = self._package("x86_64-pc-windows-msvc", self.tmp / "dist-windows")
        self.assertEqual(r.returncode, 0, r.stderr)
        zip_path = self.tmp / "dist-windows" / "coppa-0.11.0-x86_64-pc-windows-msvc.zip"
        with zipfile.ZipFile(zip_path) as zf:
            self.assertFalse([n for n in zf.namelist() if "contrib/digipi/" in n])
        self._fake_bins()
        r = self._package("universal-apple-darwin", self.tmp / "dist-macos")
        self.assertEqual(r.returncode, 0, r.stderr)
        mac_path = self.tmp / "dist-macos" / "coppa-0.11.0-universal-apple-darwin.tar.gz"
        with tarfile.open(mac_path) as tar:
            self.assertFalse([n for n in tar.getnames() if "contrib/digipi/" in n])

    def test_package_is_reproducible(self) -> None:
        env = {**os.environ, "SOURCE_DATE_EPOCH": "1762732800"}
        for target, ext in (("x86_64-unknown-linux-gnu", ""), ("x86_64-pc-windows-msvc", ".exe")):
            with self.subTest(target=target):
                self._fake_bins(ext)
                a = self._package(target, self.tmp / f"a-{target}", env)
                b = self._package(target, self.tmp / f"b-{target}", env)
                self.assertEqual(a.returncode, 0, a.stderr)
                self.assertEqual(b.returncode, 0, b.stderr)
                name = release.asset_name("0.11.0", target)
                self.assertEqual(
                    (self.tmp / f"a-{target}" / name).read_bytes(),
                    (self.tmp / f"b-{target}" / name).read_bytes(),
                )

    def test_package_fails_when_an_input_is_missing(self) -> None:
        self._fake_bins()
        self.notices.unlink()
        r = self._package("x86_64-unknown-linux-gnu", self.tmp / "dist")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(str(self.notices), r.stderr)
        self.assertFalse((self.tmp / "dist" / "coppa-0.11.0-x86_64-unknown-linux-gnu.tar.gz").exists())


FAKE_LIB_C = """#include <string.h>
#include <stddef.h>
const char *coppa_version(void) { return "0.0.0-fake"; }
size_t coppa_old_length(const char *s) { return strlen(s); }
"""


def build_fake_lib(directory: Path, soname: str, source: str = FAKE_LIB_C) -> Path:
    """A libcoppa_ffi.so with `soname` and a libcoppa_ffi.a, both from `source`."""
    directory.mkdir(parents=True, exist_ok=True)
    (directory / "fake.c").write_text(source, encoding="utf-8")
    obj = directory / "fake.o"
    for cmd in (
        ["cc", "-O0", "-fPIC", "-c", str(directory / "fake.c"), "-o", str(obj)],
        ["cc", "-shared", f"-Wl,-soname,{soname}", "-o", str(directory / "libcoppa_ffi.so"), str(obj)],
        ["ar", "rcs", str(directory / "libcoppa_ffi.a"), str(obj)],
    ):
        subprocess.run(cmd, check=True, capture_output=True)
    return directory


def run_install(script: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = {k: v for k, v in os.environ.items() if k != "DESTDIR"}
    return subprocess.run(["bash", str(script), *args], capture_output=True, text=True,
                          env=env, check=False)


@unittest.skipUnless(HAVE_ELF_TOOLS, "needs Linux with cc, ar and readelf")
class DevPackaging(unittest.TestCase):
    TARGET = "x86_64-unknown-linux-gnu"

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.version = release.read_version(REPO_ROOT / "Cargo.toml")
        self.major, self.minor = release.read_abi(HEADER)
        self.fake = build_fake_lib(self.tmp / "fake", f"libcoppa_ffi.so.{self.major}")
        self.stage = self.tmp / "stage"
        self._stage(self.stage, "--relocatable")
        self.notices = self.tmp / "notices.txt"
        self.notices.write_text("third-party notices\n", encoding="utf-8")

    def _stage(self, prefix: Path, *extra: str) -> None:
        r = run_install(INSTALL_SH, *extra, "--lib-dir", str(self.fake), "--static-libs", "-lm",
                        "--prefix", str(prefix))
        self.assertEqual(r.returncode, 0, r.stderr)

    def _package(self, out: Path, *, version: str | None = None, target: str | None = None,
                 stage: Path | None = None, env: dict[str, str] | None = None):
        return run("package-dev", "--version", version or self.version,
                   "--target", target or self.TARGET, "--stage", str(stage or self.stage),
                   "--notices", str(self.notices), "--out", str(out), env=env)

    def _assert_no_archive(self, out: Path) -> None:
        if out.exists():
            self.assertEqual(list(out.iterdir()), [], f"{out} should hold no archive")

    def test_package_dev_layout_links_and_modes(self) -> None:
        out = self.tmp / "dist"
        r = self._package(out)
        self.assertEqual(r.returncode, 0, r.stderr)
        root = f"coppa-dev-{self.version}-{self.TARGET}"
        path = out / f"{root}.tar.gz"
        self.assertEqual(r.stdout.strip(), str(path))
        major, minor = self.major, self.minor
        real = f"libcoppa_ffi.so.{major}.{minor}"
        expected = {
            "LICENSE-APACHE": ("file", 0o644),
            "LICENSE-MIT": ("file", 0o644),
            "THIRD-PARTY-LICENSES.txt": ("file", 0o644),
            "include/coppa/coppa.h": ("file", 0o644),
            "lib/libcoppa_ffi.a": ("file", 0o644),
            "lib/libcoppa_ffi.so": ("link", f"libcoppa_ffi.so.{major}"),
            f"lib/libcoppa_ffi.so.{major}": ("link", real),
            f"lib/{real}": ("file", 0o755),
            "lib/pkgconfig/coppa.pc": ("file", 0o644),
        }
        self.assertEqual(release.dev_archive_members(major, minor), sorted(expected))
        with tarfile.open(path) as tar:
            members = tar.getmembers()
            self.assertEqual(members[0].name.rstrip("/"), root)
            self.assertTrue(members[0].isdir())
            below = [m.name[len(root) + 1:] for m in members[1:]]
            self.assertTrue(all(m.name.startswith(f"{root}/") for m in members[1:]))
            # No nested directory entries, and every member in name order.
            self.assertEqual(below, sorted(expected))
            for m in members[1:]:
                name = m.name[len(root) + 1:]
                kind, value = expected[name]
                with self.subTest(name=name):
                    self.assertEqual((m.uid, m.gid, m.uname, m.gname), (0, 0, "", ""))
                    if kind == "link":
                        self.assertTrue(m.issym())
                        self.assertEqual(m.linkname, value)
                        self.assertEqual(m.mode, 0o777)
                    else:
                        self.assertTrue(m.isfile())
                        self.assertEqual(m.mode, value)

            def read(name: str) -> bytes:
                return tar.extractfile(f"{root}/{name}").read()

            for licence in ("LICENSE-APACHE", "LICENSE-MIT"):
                self.assertEqual(read(licence), (REPO_ROOT / licence).read_bytes())
            self.assertEqual(read("THIRD-PARTY-LICENSES.txt"), b"third-party notices\n")
            self.assertEqual(read("include/coppa/coppa.h"), HEADER.read_bytes())
            self.assertEqual(read(f"lib/{real}"), (self.fake / "libcoppa_ffi.so").read_bytes())
            self.assertEqual(read("lib/libcoppa_ffi.a"), (self.fake / "libcoppa_ffi.a").read_bytes())
            pc = read("lib/pkgconfig/coppa.pc").decode().splitlines()
            self.assertEqual(pc[0], "prefix=${pcfiledir}/../..")
            self.assertIn(f"Version: {self.version}", pc)
            # The links resolve once the archive is extracted.
            extracted = self.tmp / "extracted"
            tar.extractall(extracted, filter="data")
        lib = extracted / root / "lib"
        for link in ("libcoppa_ffi.so", f"libcoppa_ffi.so.{major}"):
            self.assertEqual(os.path.realpath(lib / link), str((lib / real).resolve()))

    def test_package_dev_is_reproducible(self) -> None:
        env = {**os.environ, "SOURCE_DATE_EPOCH": "1762732800"}
        a = self._package(self.tmp / "a", env=env)
        b = self._package(self.tmp / "b", env=env)
        self.assertEqual(a.returncode, 0, a.stderr)
        self.assertEqual(b.returncode, 0, b.stderr)
        name = release.dev_asset_name(self.version, self.TARGET)
        self.assertEqual((self.tmp / "a" / name).read_bytes(), (self.tmp / "b" / name).read_bytes())

    def test_package_dev_rejects_bad_stage(self) -> None:
        major = self.major

        def missing_link(stage: Path) -> None:
            (stage / "lib" / f"libcoppa_ffi.so.{major}").unlink()

        def extra_file(stage: Path) -> None:
            (stage / "lib" / "extra.txt").write_text("extra\n", encoding="utf-8")

        cases = (
            ("missing link", missing_link, f"missing lib/libcoppa_ffi.so.{major}"),
            ("extra file", extra_file, "unexpected lib/extra.txt"),
        )
        for label, damage, message in cases:
            with self.subTest(case=label):
                stage = self.tmp / f"stage-{label.replace(' ', '-')}"
                shutil.copytree(self.stage, stage, symlinks=True)
                damage(stage)
                out = self.tmp / f"out-{label.replace(' ', '-')}"
                r = self._package(out, stage=stage)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn(message, r.stderr)
                self._assert_no_archive(out)
        with self.subTest(case="absolute pc prefix"):
            stage = self.tmp / "stage-absolute"
            self._stage(stage)
            out = self.tmp / "out-absolute"
            r = self._package(out, stage=stage)
            self.assertEqual(r.returncode, 1, r.stdout)
            self.assertIn(f"prefix={stage}", r.stderr)
            self.assertIn("--relocatable", r.stderr)
            self._assert_no_archive(out)

    def test_package_dev_refuses_non_linux_target(self) -> None:
        for target in ("x86_64-pc-windows-msvc", "universal-apple-darwin"):
            with self.subTest(target=target):
                out = self.tmp / f"out-{target}"
                r = self._package(out, target=target)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("developer archives are built for Linux targets only", r.stderr)
                self._assert_no_archive(out)

    def test_package_dev_version_must_match_pc(self) -> None:
        out = self.tmp / "dist"
        r = self._package(out, version="0.0.1")
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("Version", r.stderr)
        self.assertIn(self.version, r.stderr)
        self.assertIn("expected 0.0.1", r.stderr)
        self._assert_no_archive(out)


<<<<<<< HEAD
# COP-176: the X6100 Buildroot package installs the armv7 release archive.
BUILDROOT_PKG = REPO_ROOT / "contrib" / "buildroot" / "package" / "coppa"
ARMV7 = "armv7-unknown-linux-gnueabihf"


def mk_variables(text: str) -> dict[str, str]:
    """Every `NAME = value` assignment in a Buildroot .mk file."""
    values: dict[str, str] = {}
    for line in text.splitlines():
        m = re.match(r"^([A-Z0-9_]+)\s*=\s*(.*)$", line)
        if m:
            values[m.group(1)] = m.group(2).strip()
    return values


def mk_define(text: str, name: str) -> list[str]:
    """The command lines of `define NAME ... endef`, continuations joined."""
    m = re.search(rf"^define {name}\n(.*?)^endef$", text, re.MULTILINE | re.DOTALL)
    if m is None:
        raise AssertionError(f"coppa.mk has no define {name}")
    body = m.group(1).replace("\\\n", " ")
    return [" ".join(line.split()) for line in body.splitlines() if line.strip()]


class BuildrootPackage(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.mk = (BUILDROOT_PKG / "coppa.mk").read_text(encoding="utf-8")
        self.vars = mk_variables(self.mk)
        self.version = self.vars["COPPA_VERSION"]

    def _expand(self, value: str) -> str:
        return value.replace("$(COPPA_VERSION)", self.version)

    def test_mk_names_the_armv7_release_asset(self) -> None:
        r = run("asset-name", "--version", self.version, "--target", ARMV7)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self._expand(self.vars["COPPA_SOURCE"]), r.stdout.strip())
        self.assertEqual(
            self._expand(self.vars["COPPA_SITE"]),
            f"{release.REPOSITORY}/releases/download/v{self.version}",
        )
        self.assertEqual(self.vars["COPPA_DEPENDENCIES"], "alsa-lib")
        self.assertEqual(self.vars["COPPA_LICENSE"], "MIT or Apache-2.0")

    def test_mk_installs_the_files_the_package_ships(self) -> None:
        members = release.archive_members(self.version, ARMV7)
        target = mk_define(self.mk, "COPPA_INSTALL_TARGET_CMDS")
        init = mk_define(self.mk, "COPPA_INSTALL_INIT_SYSV")
        for line in target + init:
            for rel in re.findall(r"\$\(COPPA_PKGDIR\)/(\S+)", line):
                self.assertTrue((BUILDROOT_PKG / rel).is_file(), f"{line}: {rel} is not in the package")
            for rel in re.findall(r"\$\(@D\)/(\S+)", line):
                self.assertIn(rel, members, f"{line}: the release archive has no {rel}")
        self.assertIn("$(INSTALL) -D -m 0755 $(@D)/coppad $(TARGET_DIR)/usr/bin/coppad", target)
        self.assertIn("$(INSTALL) -D -m 0755 $(@D)/coppa $(TARGET_DIR)/usr/bin/coppa", target)
        self.assertIn(
            "$(INSTALL) -D -m 0644 $(COPPA_PKGDIR)/coppad.toml.default "
            "$(TARGET_DIR)/usr/share/coppa/coppad.toml.default",
            target,
        )
        self.assertEqual(
            init,
            ["$(INSTALL) -D -m 0755 $(COPPA_PKGDIR)/S97coppad $(TARGET_DIR)/etc/init.d/S97coppad"],
        )
        self.assertTrue(os.access(BUILDROOT_PKG / "S97coppad", os.X_OK), "S97coppad is not executable")
        licences = self.vars["COPPA_LICENSE_FILES"].split()
        self.assertEqual(sorted(licences), sorted(release.BUILDROOT_LICENSE_FILES))
        for rel in licences:
            self.assertIn(rel, members, f"the release archive carries no {rel}")
        self.assertIn("$(eval $(generic-package))", self.mk)

    def test_config_in_requires_glibc_eabihf_and_selects_alsa(self) -> None:
        text = (BUILDROOT_PKG / "Config.in").read_text(encoding="utf-8")
        blocks = re.split(r"\n(?=\S)", text.strip())
        config = next(b for b in blocks if b.startswith("config BR2_PACKAGE_COPPA\n"))
        lines = [line.strip() for line in config.splitlines()]
        self.assertIn('bool "coppa"', lines)
        self.assertIn("depends on BR2_arm && BR2_ARM_EABIHF", lines)
        self.assertIn("depends on BR2_TOOLCHAIN_USES_GLIBC", lines)
        self.assertIn("select BR2_PACKAGE_ALSA_LIB", lines)
        comment = next(b for b in blocks if b.startswith("comment "))
        self.assertIn(
            "depends on !BR2_arm || !BR2_ARM_EABIHF || !BR2_TOOLCHAIN_USES_GLIBC",
            [line.strip() for line in comment.splitlines()],
        )

    def _armv7_archive(self) -> tuple[Path, dict[str, bytes]]:
        """A release archive for armv7 built by `release.py package` from a
        stand-in repository, and the licence files it holds."""
        repo = self.tmp / "repo"
        contents: dict[str, bytes] = {}
        for rel in list(release.DOC_FILES) + [r for r, _ in release.linux_doc_files(ARMV7)]:
            path = repo / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            data = f"stand-in {rel}\n".encode()
            path.write_bytes(data)
            contents[rel] = data
        bins = self.tmp / "bin"
        bins.mkdir()
        for b in release.BINARIES:
            (bins / b).write_bytes(f"fake {b}\n".encode())
        notices = self.tmp / "notices.txt"
        contents[release.NOTICES_NAME] = b"third-party notices\n"
        notices.write_bytes(contents[release.NOTICES_NAME])
        r = run("package", "--version", self.version, "--target", ARMV7, "--bin-dir", str(bins),
                "--notices", str(notices), "--out", str(self.tmp / "dist"), "--repo-root", str(repo))
        self.assertEqual(r.returncode, 0, r.stderr)
        return Path(r.stdout.strip()), contents

    def test_hash_file_from_archive(self) -> None:
        archive, contents = self._armv7_archive()
        r = run("buildroot-hash", "--archive", str(archive))
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()
        self.assertEqual(
            lines[0],
            "# Computed by tools/release/release.py buildroot-hash from the published release archive",
        )

        def sha(data: bytes) -> str:
            return hashlib.sha256(data).hexdigest()

        self.assertEqual(
            lines[1:],
            [
                f"sha256  {sha(archive.read_bytes())}  coppa-{self.version}-{ARMV7}.tar.gz",
                f"sha256  {sha(contents['LICENSE-MIT'])}  LICENSE-MIT",
                f"sha256  {sha(contents['LICENSE-APACHE'])}  LICENSE-APACHE",
                f"sha256  {sha(contents['THIRD-PARTY-LICENSES.txt'])}  THIRD-PARTY-LICENSES.txt",
            ],
        )

    def test_hash_refuses_other_targets(self) -> None:
        for name in (
            f"coppa-{self.version}-aarch64-unknown-linux-gnu.tar.gz",
            f"coppa-{self.version}-x86_64-pc-windows-msvc.zip",
            f"coppa-{self.version}-{ARMV7}.zip",
            f"coppa-latest-{ARMV7}.tar.gz",
        ):
            path = self.tmp / name
            path.write_bytes(b"not a release archive\n")
            r = run("buildroot-hash", "--archive", str(path))
            self.assertEqual(r.returncode, 1, name)
            self.assertEqual(r.stdout, "", name)
            self.assertIn(
                f"buildroot-hash: {name} is not the {ARMV7} release archive; "
                "the X6100 package uses that one",
                r.stderr,
            )
=======
# The Design section 3 listing of the COP-171 plan: every AAR entry.
AAR_LAYOUT = [
    "AndroidManifest.xml",
    "META-INF/LICENSE-APACHE",
    "META-INF/LICENSE-MIT",
    "META-INF/THIRD-PARTY-LICENSES.txt",
    "R.txt",
    "classes.jar",
    "jni/arm64-v8a/libcoppa_ffi.so",
    "jni/x86_64/libcoppa_ffi.so",
]

AAR_MANIFEST = """<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="io.github.hagaletechnologies.coppa.ffi">
    <uses-sdk android:minSdkVersion="24" />
</manifest>
"""

# The Design section 2 listing of the COP-171 plan: every zip entry.
XCFRAMEWORK_LAYOUT = [
    "CoppaFFI.xcframework/",
    "CoppaFFI.xcframework/Info.plist",
    "CoppaFFI.xcframework/LICENSE-APACHE",
    "CoppaFFI.xcframework/LICENSE-MIT",
    "CoppaFFI.xcframework/THIRD-PARTY-LICENSES.txt",
    "CoppaFFI.xcframework/ios-arm64/",
    "CoppaFFI.xcframework/ios-arm64/Headers/",
    "CoppaFFI.xcframework/ios-arm64/Headers/CoppaFFI/",
    "CoppaFFI.xcframework/ios-arm64/Headers/CoppaFFI/coppa.h",
    "CoppaFFI.xcframework/ios-arm64/Headers/CoppaFFI/module.modulemap",
    "CoppaFFI.xcframework/ios-arm64/libcoppa_ffi.a",
    "CoppaFFI.xcframework/ios-arm64-simulator/",
    "CoppaFFI.xcframework/ios-arm64-simulator/Headers/",
    "CoppaFFI.xcframework/ios-arm64-simulator/Headers/CoppaFFI/",
    "CoppaFFI.xcframework/ios-arm64-simulator/Headers/CoppaFFI/coppa.h",
    "CoppaFFI.xcframework/ios-arm64-simulator/Headers/CoppaFFI/module.modulemap",
    "CoppaFFI.xcframework/ios-arm64-simulator/libcoppa_ffi.a",
]


class MobilePackaging(unittest.TestCase):
    """release.py package-android and package-ios (COP-171). The library bytes
    are fakes: tools/ffi/mobile.py checks the binaries, release.py only packs."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.notices = self.tmp / "THIRD-PARTY-LICENSES.txt"
        self.notices.write_text("third-party notices\n", encoding="utf-8")
        self.env = {**os.environ, "SOURCE_DATE_EPOCH": "1700000000"}

    def _jni(self, *abis: str, extra: str | None = None) -> Path:
        jni = self.tmp / "jni"
        for abi in abis:
            (jni / abi).mkdir(parents=True)
            (jni / abi / "libcoppa_ffi.so").write_bytes(f"fake {abi} library".encode())
        if extra:
            (jni / extra).parent.mkdir(parents=True, exist_ok=True)
            (jni / extra).write_bytes(b"extra")
        return jni

    def _android(self, jni: Path, out: Path):
        return run("package-android", "--version", "0.21.0", "--jni", str(jni),
                   "--notices", str(self.notices), "--out", str(out), env=self.env)

    def _xcframework(self, *, extra_slice: str | None = None, plist: bool = True,
                     name: str = "CoppaFFI.xcframework") -> Path:
        fw = self.tmp / "out" / name
        fw.mkdir(parents=True)
        if plist:
            (fw / "Info.plist").write_bytes(b"<plist/>")
        for ident in ("ios-arm64", "ios-arm64-simulator", *([extra_slice] if extra_slice else [])):
            headers = fw / ident / "Headers" / "CoppaFFI"
            headers.mkdir(parents=True)
            shutil.copyfile(HEADER, headers / "coppa.h")
            (headers / "module.modulemap").write_text("module CoppaFFI {}\n", encoding="utf-8")
            (fw / ident / "libcoppa_ffi.a").write_bytes(f"fake {ident} archive".encode())
        return fw

    def _ios(self, fw: Path, out: Path):
        return run("package-ios", "--version", "0.21.0", "--xcframework", str(fw),
                   "--notices", str(self.notices), "--out", str(out), env=self.env)

    def test_package_android_layout_and_modes(self) -> None:
        jni = self._jni("arm64-v8a", "x86_64")
        out = self.tmp / "dist"
        r = self._android(jni, out)
        self.assertEqual(r.returncode, 0, r.stderr)
        path = out / "coppa-ffi-0.21.0-android.aar"
        self.assertEqual(r.stdout.strip(), str(path))
        with zipfile.ZipFile(path) as zf:
            infos = zf.infolist()
            self.assertEqual([i.filename for i in infos], AAR_LAYOUT)
            for info in infos:
                mode = (info.external_attr >> 16) & 0o777
                want = 0o755 if info.filename.endswith(".so") else 0o644
                self.assertEqual(mode, want, info.filename)
            self.assertEqual(zf.read("AndroidManifest.xml").decode(), AAR_MANIFEST)
            self.assertEqual(zf.read("R.txt"), b"")
            self.assertEqual(zf.read("jni/arm64-v8a/libcoppa_ffi.so"), b"fake arm64-v8a library")
            self.assertEqual(zf.read("jni/x86_64/libcoppa_ffi.so"), b"fake x86_64 library")
            self.assertEqual(zf.read("META-INF/LICENSE-MIT"),
                             (REPO_ROOT / "LICENSE-MIT").read_bytes())
            self.assertEqual(zf.read("META-INF/THIRD-PARTY-LICENSES.txt"), b"third-party notices\n")
            classes = zipfile.ZipFile(io.BytesIO(zf.read("classes.jar")))
            self.assertEqual(classes.namelist(), ["META-INF/MANIFEST.MF"])
            self.assertEqual(classes.read("META-INF/MANIFEST.MF"),
                             b"Manifest-Version: 1.0\r\nCreated-By: coppa release.py\r\n\r\n")

    def test_package_android_is_reproducible(self) -> None:
        jni = self._jni("arm64-v8a", "x86_64")
        first = self._android(jni, self.tmp / "a")
        second = self._android(jni, self.tmp / "b")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        name = "coppa-ffi-0.21.0-android.aar"
        self.assertEqual((self.tmp / "a" / name).read_bytes(), (self.tmp / "b" / name).read_bytes())

    def test_package_android_rejects_bad_stage(self) -> None:
        cases = {
            "no x86_64": (("arm64-v8a",), None, "missing x86_64/libcoppa_ffi.so"),
            "extra armeabi-v7a": (("arm64-v8a", "x86_64", "armeabi-v7a"), None,
                                  "unexpected armeabi-v7a/"),
            "extra file": (("arm64-v8a", "x86_64"), "x86_64/libjnidispatch.so",
                           "unexpected x86_64/libjnidispatch.so"),
        }
        for label, (abis, extra, message) in cases.items():
            with self.subTest(case=label):
                shutil.rmtree(self.tmp / "jni", ignore_errors=True)
                out = self.tmp / "dist"
                shutil.rmtree(out, ignore_errors=True)
                r = self._android(self._jni(*abis, extra=extra), out)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn(message, r.stderr)
                self.assertFalse(out.exists() and any(out.iterdir()))

    def test_package_ios_zip_layout(self) -> None:
        fw = self._xcframework()
        out = self.tmp / "dist"
        r = self._ios(fw, out)
        self.assertEqual(r.returncode, 0, r.stderr)
        path = out / "coppa-ffi-0.21.0-ios.xcframework.zip"
        self.assertEqual(r.stdout.strip(), str(path))
        with zipfile.ZipFile(path) as zf:
            infos = zf.infolist()
            self.assertEqual([i.filename for i in infos], XCFRAMEWORK_LAYOUT)
            for info in infos:
                mode = (info.external_attr >> 16) & 0o777
                self.assertEqual(mode, 0o755 if info.filename.endswith("/") else 0o644,
                                 info.filename)
            self.assertEqual(zf.read("CoppaFFI.xcframework/ios-arm64/Headers/CoppaFFI/coppa.h"),
                             HEADER.read_bytes())
            self.assertEqual(zf.read("CoppaFFI.xcframework/LICENSE-APACHE"),
                             (REPO_ROOT / "LICENSE-APACHE").read_bytes())

    def test_package_ios_is_reproducible(self) -> None:
        fw = self._xcframework()
        first = self._ios(fw, self.tmp / "a")
        second = self._ios(fw, self.tmp / "b")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        name = "coppa-ffi-0.21.0-ios.xcframework.zip"
        self.assertEqual((self.tmp / "a" / name).read_bytes(), (self.tmp / "b" / name).read_bytes())

    def test_package_ios_rejects_bad_xcframework(self) -> None:
        cases = {
            "no Info.plist": ({"plist": False}, "has no Info.plist"),
            "another directory name": ({"name": "Coppa.xcframework"},
                                       "is not named CoppaFFI.xcframework"),
            "a third slice": ({"extra_slice": "ios-x86_64-simulator"}, "expected ['Info.plist'"),
        }
        for label, (kwargs, message) in cases.items():
            with self.subTest(case=label):
                shutil.rmtree(self.tmp / "out", ignore_errors=True)
                out = self.tmp / "dist"
                shutil.rmtree(out, ignore_errors=True)
                r = self._ios(self._xcframework(**kwargs), out)
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn(message, r.stderr)
                self.assertFalse(out.exists() and any(out.iterdir()))
>>>>>>> 122ee298fce71c05161621ab5126afebd38ea094


class Checksums(unittest.TestCase):
    def test_sums_lists_archives_sorted_in_sha256sum_format(self) -> None:
        tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, tmp)
        files = {
            "coppa-0.11.0-x86_64-pc-windows-msvc.zip": b"zip",
            "coppa-0.11.0-aarch64-unknown-linux-gnu.tar.gz": b"arm",
            "coppa-0.11.0-universal-apple-darwin.tar.gz": b"mac",
            "coppa-ffi-0.11.0-android.aar": b"aar",
            "coppa-ffi-0.11.0-ios.xcframework.zip": b"xcframework",
            "notes.md": b"not an archive",
            "other.tar.gz": b"not ours",
        }
        for name, data in files.items():
            (tmp / name).write_bytes(data)
        r = run("sums", str(tmp))
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = (tmp / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
        archives = sorted(n for n in files if n.startswith("coppa-"))
        self.assertEqual([line.split("  ", 1)[1] for line in lines], archives)
        for line in lines:
            self.assertRegex(line, r"^[0-9a-f]{64}  coppa-\S+$")
            digest, name = line.split("  ", 1)
            self.assertEqual(digest, hashlib.sha256(files[name]).hexdigest())
        if shutil.which("sha256sum"):
            check = subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=tmp,
                                   capture_output=True, text=True, check=False)
            self.assertEqual(check.returncode, 0, check.stdout + check.stderr)


class Notes(unittest.TestCase):
    def test_notes_state_pre_1_0_and_no_ota(self) -> None:
        r = run("notes", "--version", "0.11.0")
        self.assertEqual(r.returncode, 0, r.stderr)
        first_paragraph = r.stdout.split("\n\n", 1)[0]
        for phrase in ("pre-1.0", "simulation-validated only",
                       "no over-the-air validation yet", "COP-20"):
            with self.subTest(phrase=phrase):
                self.assertIn(phrase, " ".join(first_paragraph.split()))

    def test_notes_carry_version_everywhere(self) -> None:
        r = run("notes", "--version", "0.11.0")
        self.assertEqual(r.returncode, 0, r.stderr)
        for target in release.TARGETS:
            self.assertIn(release.asset_name("0.11.0", target), r.stdout)
        for crate in ("coppa-cli", "coppa-daemon"):
            self.assertIn(
                f"cargo binstall --git https://github.com/HagaleTechnologies/coppa {crate}@0.11.0",
                r.stdout,
            )
        self.assertIsNone(re.search(r"\{[A-Za-z_][A-Za-z0-9_-]*\}", r.stdout))

    def test_notes_list_developer_archives(self) -> None:
        r = run("notes", "--version", "0.11.0")
        self.assertEqual(r.returncode, 0, r.stderr)
        for target in release.LINUX_TARGETS:
            with self.subTest(target=target):
                self.assertIn(f"`{release.dev_asset_name('0.11.0', target)}`", r.stdout)
        self.assertIn("lib/pkgconfig/coppa.pc", r.stdout)
        self.assertIn("libcoppa_ffi.so.1", r.stdout)

    def test_notes_list_mobile_assets(self) -> None:
        r = run("notes", "--version", "0.21.0")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn(
            "| iOS library (XCFramework: arm64 device and arm64 simulator, iOS 15 or later) "
            "| `coppa-ffi-0.21.0-ios.xcframework.zip` |", r.stdout)
        self.assertIn(
            "| Android library (AAR: arm64-v8a and x86_64, Android 7.0, API 24, or later) "
            "| `coppa-ffi-0.21.0-android.aar` |", r.stdout)
        self.assertIn(
            "The two `coppa-ffi-` files hold the same C library for phone apps: static for iOS, "
            "shared for Android.", " ".join(r.stdout.split()))

    def test_notes_refuse_leftover_placeholders(self) -> None:
        tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, tmp)
        template = tmp / "notes.md"
        template.write_text("coppa {version} {unknown}\n", encoding="utf-8")
        r = run("notes", "--version", "0.11.0", "--template", str(template))
        self.assertEqual(r.returncode, 1)
        self.assertIn("{unknown}", r.stderr)

    def test_first_release_notes_link_history(self) -> None:
        link = "https://github.com/HagaleTechnologies/coppa/commits/v0.11.0"
        first = run("notes", "--version", "0.11.0", "--first")
        later = run("notes", "--version", "0.11.0")
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn(link, first.stdout)
        self.assertIn("This is the first tagged release.", first.stdout)
        self.assertNotIn(link, later.stdout)


def substitute(template: str, values: dict[str, str]) -> str:
    """cargo-binstall's `{ key }` substitution, as its metadata docs describe it."""

    def repl(match: re.Match[str]) -> str:
        key = match.group(1)
        if key not in values:
            raise KeyError(f"unknown binstall placeholder {key!r} in {template!r}")
        return values[key]

    return re.sub(r"\{\s*([a-z-]+)\s*\}", repl, template)


class Binstall(unittest.TestCase):
    def test_binstall_metadata_matches_release_assets(self) -> None:
        root = tomllib.loads((REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        version = root["workspace"]["package"]["version"]
        for crate, binary in (("coppa-cli", "coppa"), ("coppa-daemon", "coppad")):
            manifest = tomllib.loads(
                (REPO_ROOT / "crates" / crate / "Cargo.toml").read_text(encoding="utf-8")
            )
            package = manifest["package"]
            repo = package["repository"]
            if repo == {"workspace": True}:
                repo = root["workspace"]["package"]["repository"]
            self.assertEqual(repo, release.REPOSITORY)
            self.assertIn(binary, [b["name"] for b in manifest["bin"]])
            meta = package["metadata"]["binstall"]
            for target in release.TARGETS:
                with self.subTest(crate=crate, target=target):
                    settings = {k: v for k, v in meta.items() if k != "overrides"}
                    settings.update(meta.get("overrides", {}).get(target, {}))
                    windows = target == release.WINDOWS_TARGET
                    values = {
                        "repo": repo,
                        "version": version,
                        "target": target,
                        "archive-suffix": ".zip" if windows else ".tar.gz",
                        "bin": binary,
                        "binary-ext": ".exe" if windows else "",
                    }
                    self.assertEqual(settings["pkg-fmt"], "zip" if windows else "tgz")
                    self.assertEqual(
                        substitute(settings["pkg-url"], values),
                        f"{release.REPOSITORY}/releases/download/v{version}/"
                        + release.asset_name(version, target),
                    )
                    bin_path = substitute(settings["bin-dir"], values)
                    self.assertEqual(
                        bin_path,
                        f"coppa-{version}-{target}/{binary}{values['binary-ext']}",
                    )
                    # The path binstall extracts is one `package` writes.
                    below_top = bin_path.split("/", 1)[1]
                    self.assertIn(below_top, release.archive_members(version, target))


def features(manifest: Path) -> set[str]:
    data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    return set(data["features"]) - {"default"}


class Workflow(unittest.TestCase):
    def _text(self) -> str:
        self.assertTrue(WORKFLOW.is_file(), f"{WORKFLOW} is missing")
        return WORKFLOW.read_text(encoding="utf-8")

    def test_release_workflow_features_match_daemon(self) -> None:
        m = re.search(r"^\s*RELEASE_FEATURES:\s*(\S+)\s*$", self._text(), re.MULTILINE)
        self.assertIsNotNone(m, "release.yml has no RELEASE_FEATURES line")
        entries = m.group(1).strip("\"'").split(",")
        self.assertEqual(len(entries), len(set(entries)), "duplicate RELEASE_FEATURES entry")
        by_crate: dict[str, set[str]] = {}
        for entry in entries:
            crate, _, feature = entry.partition("/")
            self.assertTrue(feature, f"{entry!r} is not package-qualified")
            by_crate.setdefault(crate, set()).add(feature)
        self.assertEqual(set(by_crate), {"coppa-cli", "coppa-daemon"})
        daemon = features(REPO_ROOT / "crates" / "coppa-daemon" / "Cargo.toml")
        cli = features(REPO_ROOT / "crates" / "coppa-cli" / "Cargo.toml")
        self.assertEqual(by_crate["coppa-daemon"], daemon - EXCLUDED_DAEMON_FEATURES)
        self.assertEqual(by_crate["coppa-cli"], cli - {"file-backend"})
        # The ticket's five features all ship.
        self.assertLessEqual(
            {"cpal-backend", "websocket", "serial-ptt", "gpio-ptt", "kiss-tnc"},
            by_crate["coppa-daemon"],
        )

    def test_release_workflow_pins(self) -> None:
        lines = self._text().splitlines()
        uses = [line for line in lines if re.match(r"^\s*(-\s+)?uses:", line)]
        self.assertTrue(uses, "release.yml has no uses: lines")
        for line in uses:
            with self.subTest(line=line.strip()):
                self.assertRegex(line, r"uses:\s*[\w.-]+/[\w./-]+@[0-9a-f]{40}\s+#\s*\S+\s*$")
        self.assertNotIn("Swatinem/rust-cache", "\n".join(lines))
        for start, body in run_blocks(lines):
            with self.subTest(run_line=start + 1):
                self.assertNotIn("${{", body)

    def _job(self, name: str, next_job: str | None) -> list[str]:
        text = self._text()
        start = text.index(f"\n  {name}:\n")
        end = text.index(f"\n  {next_job}:\n", start) if next_job else len(text)
        return text[start:end].splitlines()

    def test_release_workflow_builds_developer_archives(self) -> None:
        text = self._text()
        paths = text.split("  pull_request:", 1)[1].split("  workflow_dispatch:", 1)[0]
        for path in ("tools/ffi/**", "crates/coppa-ffi/**"):
            self.assertIn(f"- '{path}'", paths)
        lines = self._job("linux", "windows")
        blocks = run_blocks(lines)

        def step(*needles: str) -> int:
            found = [i for i, body in blocks if all(n in body for n in needles)]
            self.assertEqual(len(found), 1, f"expected one linux step with {needles}, found {found}")
            return found[0]

        install = step("tools/ffi/install.sh", "--relocatable", "--cargo cargo-zigbuild",
                       '--target "$TARGET.2.31"', '--prefix "$RUNNER_TEMP/coppa-dev"')
        inspect = step('smoke-linux.sh inspect-lib "$TARGET" "$RUNNER_TEMP/coppa-dev"')
        run_lib = step('smoke-linux.sh run-lib "$TARGET" "$RUNNER_TEMP/coppa-dev" "$RUNNER_TEMP/runtime"')
        package = step("release.py package-dev", '--stage "$RUNNER_TEMP/coppa-dev"', "--out dist",
                       "SOURCE_DATE_EPOCH", "tar -tzvf", "asset-name --dev")
        binaries = step("smoke-linux.sh run ")
        upload = next(i for i, line in enumerate(lines) if "name: dist-${{ matrix.target }}" in line)
        self.assertLess(binaries, install)
        self.assertLess(install, inspect)
        self.assertLess(inspect, run_lib)
        self.assertLess(run_lib, package)
        self.assertLess(package, upload)

    def _mobile_job(self, name: str, next_job: str, title: str, runner: str, targets: str,
                    upload: str) -> tuple[list[str], list[tuple[int, str]]]:
        lines = self._job(name, next_job)
        text = "\n".join(lines)
        self.assertIn(f"    name: {title}\n", text)
        self.assertIn(f"    runs-on: {runner}\n", text)
        self.assertIn("    needs: [verify, notices]\n", text)
        self.assertNotRegex(text, r"(?m)^    if:")
        self.assertIn(f"          targets: {targets}\n", text)
        self.assertEqual(sum(f"name: {upload}" in line for line in lines), 1)
        return lines, run_blocks(lines)

    def _one(self, blocks: list[tuple[int, str]], *needles: str) -> int:
        found = [i for i, body in blocks if all(n in body for n in needles)]
        self.assertEqual(len(found), 1, f"expected one step with {needles}, found {found}")
        return found[0]

    def test_release_workflow_builds_the_ios_xcframework(self) -> None:
        lines, blocks = self._mobile_job("ios", "android", "Build the iOS XCFramework", "macos-15",
                                         "aarch64-apple-ios,aarch64-apple-ios-sim", "dist-ios")
        build = self._one(blocks, "tools/ffi/package-ios.sh")
        package = self._one(blocks, "release.py package-ios", "SOURCE_DATE_EPOCH", "--out dist",
                            "--mobile ios")
        upload = next(i for i, line in enumerate(lines) if "name: dist-ios" in line)
        self.assertLess(build, package)
        self.assertLess(package, upload)

    def test_release_workflow_builds_the_android_aar(self) -> None:
        lines, blocks = self._mobile_job("android", "publish", "Build the Android AAR",
                                         "ubuntu-24.04",
                                         "aarch64-linux-android,x86_64-linux-android",
                                         "dist-android")
        install = self._one(blocks, "tools/ffi/install-android-ndk.sh")
        build = self._one(blocks, "tools/ffi/package-android.sh", '--ndk "$COPPA_NDK"')
        package = self._one(blocks, "release.py package-android", "SOURCE_DATE_EPOCH",
                            "--out dist", "--mobile android")
        upload = next(i for i, line in enumerate(lines) if "name: dist-android" in line)
        self.assertLess(install, build)
        self.assertLess(build, package)
        self.assertLess(package, upload)

    def test_publish_needs_every_build_job(self) -> None:
        lines = self._job("publish", None)
        needs = [line.strip() for line in lines if line.strip().startswith("needs:")]
        self.assertEqual(needs, ["needs: [verify, linux, windows, macos, ios, android]"])

    def test_publish_expects_every_asset(self) -> None:
        text = self._text()
        self.assertNotIn("Exactly the five archives", text)
        self.assertNotIn("Exactly the eight archives", text)
        lines = self._job("publish", None)
        start = next(i for i, line in enumerate(lines) if "name: Exactly the ten archives" in line)
        body = next(b for i, b in run_blocks(lines) if i > start)
        self.assertIn('expected=$(python3 tools/release/release.py assets --version "$VERSION"', body)
        self.assertIn("find dist -maxdepth 1 -type f", body)
        self.assertIn("exit 1", body)


SMOKE = HERE / "smoke-linux.sh"

# Stands in for the Debian 11 ld-2.31.so: drop `--library-path DIR`, run the rest.
FAKE_LOADER = '#!/bin/sh\nshift 2\nexec "$@"\n'
FAKE_COPPA = """#!/bin/sh
case $1 in
  --version) printf 'coppa 0.11.0\\ncommit: 0123456789ab\\nfeatures: cpal-backend,file-backend,kiss-tnc\\n' ;;
  loopback) echo 'PASS: Loopback test successful!' ;;
esac
"""
# Prints a good banner, then exits with $FAKE_COPPAD_STATUS.
FAKE_COPPAD = """#!/bin/sh
if [ "$1" = --version ]; then echo 'coppad 0.11.0'; exit 0; fi
echo 'INFO coppad: coppad - Coppa Daemon starting version="0.11.0" git_sha="0123456789ab" \
features=ardop,cpal-backend,gpio-ptt,kiss-tnc,mdns,serial-ptt,websocket'
exit "$FAKE_COPPAD_STATUS"
"""


class SmokeRun(unittest.TestCase):
    def _smoke_run(self, coppad_status: int) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "root"
            bindir = Path(tmp) / "bin"
            (root / "lib" / "x86_64-linux-gnu").mkdir(parents=True)
            bindir.mkdir()
            for path, body in (
                (root / "lib" / "x86_64-linux-gnu" / "ld-2.31.so", FAKE_LOADER),
                (bindir / "coppa", FAKE_COPPA),
                (bindir / "coppad", FAKE_COPPAD),
            ):
                path.write_text(body, encoding="utf-8")
                path.chmod(0o755)
            return subprocess.run(
                ["bash", str(SMOKE), "run", "x86_64-unknown-linux-gnu", str(bindir), str(root), "0.11.0"],
                capture_output=True,
                text=True,
                env={**os.environ, "FAKE_COPPAD_STATUS": str(coppad_status)},
                check=False,
            )

    def test_coppad_banner_run_accepts_only_expected_exit_statuses(self) -> None:
        # 1: no sound card, startup error after the banner. 124: timeout
        # stopped a daemon that was still running.
        for status in (1, 124):
            with self.subTest(status=status):
                result = self._smoke_run(status)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("smoke run passed", result.stdout)
        # Stopping by itself (0), a panic (101), timeout failing (125) or a
        # crash (139) fails the run even though the banner printed.
        for status in (0, 101, 125, 139):
            with self.subTest(status=status):
                result = self._smoke_run(status)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f"coppad exited with status {status}", result.stderr)

    def test_smoke_script_masks_no_failure(self) -> None:
        # Under set -e a failed check fails the release step; `|| true` would
        # let a failing command through instead.
        for n, line in enumerate(SMOKE.read_text(encoding="utf-8").splitlines(), 1):
            with self.subTest(line=n):
                self.assertNotRegex(line, r"\|\|\s*true\b")


# A two-function coppa.h in cbindgen's layout: each declaration starts on a
# COPPA_API line, and a deprecated one carries its name two lines down.
FAKE_SMOKE_HEADER = """#ifndef COPPA_H
#define COPPA_H
#include <stddef.h>
#ifndef COPPA_API
#define COPPA_API
#endif
#define COPPA_DEPRECATED(msg)
#define COPPA_ABI_VERSION_MAJOR 1
#define COPPA_ABI_VERSION_MINOR 1
COPPA_API const char *coppa_version(void);
COPPA_API
COPPA_DEPRECATED("use coppa_version")
size_t coppa_old_length(const char *s);
#endif
"""


@unittest.skipUnless(
    HAVE_ELF_TOOLS and shutil.which("nm") and platform.machine() == "x86_64",
    "needs x86-64 Linux with cc, ar, readelf and nm",
)
class SmokeLib(unittest.TestCase):
    TARGET = "x86_64-unknown-linux-gnu"

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        # A repository tree whose coppa.h is the fake one, for install.sh.
        repo = self.tmp / "repo"
        (repo / "tools" / "ffi").mkdir(parents=True)
        (repo / "crates" / "coppa-ffi").mkdir(parents=True)
        for name in ("install.sh", "coppa.pc.in"):
            shutil.copy2(INSTALL_SH.parent / name, repo / "tools" / "ffi" / name)
        (repo / "crates" / "coppa-ffi" / "coppa.h").write_text(FAKE_SMOKE_HEADER, encoding="utf-8")
        (repo / "Cargo.toml").write_text('[workspace.package]\nversion = "0.18.0"\n', encoding="utf-8")
        self.install = repo / "tools" / "ffi" / "install.sh"
        self.prefix = self.tmp / "prefix"

    def _stage(self, source: str = FAKE_LIB_C) -> None:
        fake = build_fake_lib(self.tmp / "fake", "libcoppa_ffi.so.1", source)
        r = run_install(self.install, "--lib-dir", str(fake), "--static-libs", "-lc",
                        "--prefix", str(self.prefix))
        self.assertEqual(r.returncode, 0, r.stderr)

    def _inspect(self) -> subprocess.CompletedProcess[str]:
        return subprocess.run(["bash", str(SMOKE), "inspect-lib", self.TARGET, str(self.prefix)],
                              capture_output=True, text=True, check=False)

    def test_inspect_lib_accepts_a_matching_library(self) -> None:
        self._stage()
        r = self._inspect()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("highest GLIBC_2.2.5", r.stdout)
        self.assertIn("SONAME libcoppa_ffi.so.1, 2 exported functions match coppa.h", r.stdout)

    def test_inspect_lib_rejects_wrong_soname(self) -> None:
        self._stage()
        wrong = build_fake_lib(self.tmp / "wrong", "libcoppa_ffi.so.2")
        real = self.prefix / "lib" / "libcoppa_ffi.so.1.1"
        shutil.copyfile(wrong / "libcoppa_ffi.so", real)
        r = self._inspect()
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("SONAME 'libcoppa_ffi.so.2', expected 'libcoppa_ffi.so.1'", r.stderr)

    def test_inspect_lib_rejects_export_mismatch(self) -> None:
        self._stage(FAKE_LIB_C + "int coppa_extra(void) { return 1; }\n")
        r = self._inspect()
        self.assertNotEqual(r.returncode, 0, r.stdout)
        self.assertIn("functions coppa.h declares (<) against functions", r.stderr)
        self.assertIn("> coppa_extra", r.stderr)
        self.assertIn("exports differ from the functions", r.stderr)


def run_blocks(lines: list[str]) -> list[tuple[int, str]]:
    """(line index, text) of every `run:` value, including block scalars."""
    blocks = []
    i = 0
    while i < len(lines):
        m = re.match(r"^(\s*)(-\s+)?run:\s*(.*)$", lines[i])
        if not m:
            i += 1
            continue
        indent = len(m.group(1)) + len(m.group(2) or "")
        value = m.group(3)
        body = [value]
        j = i + 1
        if value.strip() and value.strip()[0] in "|>":
            while j < len(lines):
                line = lines[j]
                if line.strip() and len(line) - len(line.lstrip()) <= indent:
                    break
                body.append(line)
                j += 1
        blocks.append((i, "\n".join(body)))
        i = j
    return blocks


if __name__ == "__main__":
    unittest.main()

class DebianCandidate(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        for name in release.BINARIES:
            (self.bin / name).write_bytes(b"#!/bin/sh\nexit 0\n")
        self.notices = self.tmp / "notices.txt"
        self.notices.write_text("Test notice\n")

    def package(self, target: str):
        return run("deb", "--version", "0.17.0", "--target", target,
                   "--bin-dir", str(self.bin), "--notices", str(self.notices),
                   "--out", str(self.tmp / "out"))

    def test_deb_payload_and_metadata(self) -> None:
        for target, arch in release.DEB_ARCH.items():
            with self.subTest(arch=arch):
                result = self.package(target)
                self.assertEqual(result.returncode, 0, result.stderr)
                package = self.tmp / "out" / f"coppa_0.17.0_{arch}.deb"
                metadata = subprocess.check_output(["dpkg-deb", "-f", str(package)], text=True)
                self.assertIn(f"Architecture: {arch}", metadata)
                self.assertIn("libasound2t64 | libasound2", metadata)
                self.assertIn("Section: hamradio", metadata)
                self.assertIn("Priority: optional", metadata)
                self.assertIn(f"Homepage: {release.REPOSITORY}", metadata)
                self.assertIn("Maintainer: Tony Hagale <tony@hagale.net>", metadata)
                self.assertNotIn(".invalid", metadata)
                contents = subprocess.check_output(["dpkg-deb", "-c", str(package)], text=True)
                for name in ("usr/bin/coppa", "usr/bin/coppad", "lib/systemd/system/coppad.service",
                             "LICENSE-MIT", "coppad.toml.example"):
                    self.assertIn(name, contents)
                self.assertIn("-rwxr-xr-x", contents)

    def sandbox_script(self, name: str, *args: str, disabled: bool = False,
                      deny_start: bool = False):
        root = self.tmp / "sandbox"
        etc = root / "etc/coppa"
        state = root / "state"
        systemd = root / "run/systemd/system"
        systemd.mkdir(parents=True, exist_ok=True)
        shims = root / "shims"
        shims.mkdir(exist_ok=True)
        log = root / "commands.log"
        shim = """#!/bin/sh
printf '%s %s\n' "$(basename "$0")" "$*" >> "$COPPA_TEST_LOG"
case "$(basename "$0")" in
  getent) [ "$2" != coppa ] && [ "$2" != gpio ]; exit $? ;;
  id) exit 1 ;;
  install) for arg do last=$arg; done; mkdir -p "$last" ;;
  systemctl) if [ "$1" = is-active ] || [ "$1" = is-enabled ]; then [ "$COPPA_TEST_DISABLED" != 1 ]; exit $?; fi ;;
  deb-systemd-invoke) [ "$COPPA_TEST_DENY_START" = 1 ] && exit 1 ;;
  deb-systemd-helper) if [ "$1" = --quiet ] && [ "$2" = was-enabled ]; then [ "$COPPA_TEST_DISABLED" != 1 ]; exit $?; fi ;;
esac
exit 0
"""
        for command in ("getent", "id", "addgroup", "adduser", "install", "systemctl",
                        "deb-systemd-helper", "deb-systemd-invoke"):
            path = shims / command
            path.write_text(shim)
            path.chmod(0o755)
        before = log.read_text() if log.exists() else ""
        source = (REPO_ROOT / "tools/release/debian" / name).read_text()
        source = source.replace("/etc/coppa", str(etc))
        source = source.replace("/var/lib/coppa-appliance", str(state))
        source = source.replace("/run/systemd/system", str(systemd))
        source = source.replace("/usr/bin/deb-systemd-helper", str(shims / "deb-systemd-helper"))
        source = source.replace("/usr/bin/deb-systemd-invoke", str(shims / "deb-systemd-invoke"))
        script = root / name
        script.write_text(source)
        env = {**os.environ, "PATH": str(shims) + os.pathsep + os.environ["PATH"],
               "COPPA_TEST_LOG": str(log), "COPPA_TEST_DISABLED": "1" if disabled else "0",
               "COPPA_TEST_DENY_START": "1" if deny_start else "0"}
        result = subprocess.run(["sh", str(script), *args], env=env, text=True,
                                capture_output=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        return root, (log.read_text() if log.exists() else "")[len(before):]

    def test_deb_abort_remove_starts_unit_prerm_stopped(self) -> None:
        root, stopped = self.sandbox_script("prerm", "remove")
        self.assertIn("deb-systemd-invoke stop coppad.service", stopped)
        _, restored = self.sandbox_script("postinst", "abort-remove")
        self.assertIn("systemctl daemon-reload", restored)
        self.assertIn("deb-systemd-invoke start coppad.service", restored)
        for command in ("addgroup", "adduser", "install -d", "deb-systemd-helper"):
            self.assertNotIn(command, restored)
        self.assertFalse((root / "etc/coppa/setup-token").exists())

    def test_deb_abort_upgrade_and_abort_deconfigure_start_unit(self) -> None:
        for args in (("abort-upgrade", "0.17.0"),
                     ("abort-deconfigure", "in-favour", "coppa", "0.17.0")):
            with self.subTest(args=args):
                _, commands = self.sandbox_script("postinst", *args)
                self.assertIn("systemctl daemon-reload", commands)
                self.assertIn("deb-systemd-invoke start coppad.service", commands)
                for command in ("addgroup", "adduser", "install -d", "deb-systemd-helper"):
                    self.assertNotIn(command, commands)

    def test_deb_abort_respects_disabled_unit(self) -> None:
        _, commands = self.sandbox_script("postinst", "abort-remove", disabled=True)
        self.assertIn("systemctl daemon-reload", commands)
        self.assertNotIn("deb-systemd-invoke", commands)
        self.assertNotIn("deb-systemd-helper", commands)

    def test_deb_abort_remove_survives_policy_denial(self) -> None:
        _, commands = self.sandbox_script("postinst", "abort-remove", deny_start=True)
        self.assertIn("deb-systemd-invoke start coppad.service", commands)

    def test_deb_first_configure(self) -> None:
        scripts = REPO_ROOT / "tools/release/debian"
        postinst = (scripts / "postinst").read_text()
        self.assertIn("openssl rand -hex 16", postinst)
        self.assertIn("deb-systemd-helper enable", postinst)
        self.assertIn("deb-systemd-invoke start", postinst)
        self.assertIn("if [ ! -e /etc/coppa/setup-token ]", postinst)
        self.assertIn("LoadCredential=setup-token", (scripts / "coppad.service").read_text())
        root, commands = self.sandbox_script("postinst", "configure")
        token = root / "etc/coppa/setup-token"
        self.assertEqual(len(token.read_text().strip()), 32)
        self.assertEqual(token.stat().st_mode & 0o777, 0o600)
        # The admin directory must stay searchable by the service account:
        # with 0700 the daemon cannot stat the admin config and exits before
        # serving setup, while the token itself stays root-only at 0600.
        self.assertIn("install -d -o root -g root -m 0711", commands)
        self.assertIn("deb-systemd-helper enable", commands)
        self.assertIn("deb-systemd-invoke start", commands)
        original = token.read_text()
        # A retry of a failed first install (still an empty previous version)
        # must enable and start again, or the unit stays disabled and stopped.
        _, retry = self.sandbox_script("postinst", "configure")
        self.assertEqual(token.read_text(), original)
        self.assertIn("deb-systemd-helper enable", retry)
        self.assertIn("deb-systemd-invoke start", retry)

    def test_deb_first_configure_with_retained_token_still_enables(self) -> None:
        # First configure with an operator-owned token already present: the
        # token is preserved, and enablement/start must not depend on the
        # package having created the token itself.
        directory = self.tmp / "sandbox" / "etc/coppa"
        directory.mkdir(parents=True)
        (directory / "setup-token").write_text("operator-owned-token")
        root, commands = self.sandbox_script("postinst", "configure")
        self.assertEqual((root / "etc/coppa/setup-token").read_text(), "operator-owned-token")
        self.assertIn("deb-systemd-helper enable", commands)
        self.assertIn("deb-systemd-invoke start", commands)

    def test_deb_first_configure_provisions_before_starting(self) -> None:
        # Account, admin directory and unit enablement happen before the
        # service is asked to start.
        _, commands = self.sandbox_script("postinst", "configure")
        marks = {
            "account": commands.find("addgroup --system coppa"),
            "admin directory": commands.find("install -d -o root -g root -m 0711"),
            "enable": commands.find("deb-systemd-helper enable"),
            "start": commands.find("deb-systemd-invoke start"),
        }
        for name, position in marks.items():
            self.assertGreaterEqual(position, 0, f"missing {name} call")
        self.assertLess(marks["account"], marks["admin directory"])
        self.assertLess(marks["admin directory"], marks["enable"])
        self.assertLess(marks["enable"], marks["start"])

    def test_deb_service_policy_denial_does_not_fail_configure(self) -> None:
        # deb-systemd-invoke is policy-aware: a denied start must be logged,
        # not fail the package configuration.
        _, commands = self.sandbox_script("postinst", "configure", deny_start=True)
        self.assertIn("deb-systemd-invoke start coppad.service", commands)

    def test_deb_upgrade_keeps_admin_directory_and_disabled_unit(self) -> None:
        # An upgrade must not reset an administrator's choices: the existing
        # /etc/coppa mode stays as set, and a unit the administrator disabled
        # is only state-tracked, never re-enabled or started.
        root, _ = self.sandbox_script("postinst", "configure")
        directory = root / "etc/coppa"
        directory.chmod(0o750)
        _, upgrade = self.sandbox_script("postinst", "configure", "0.16.0", disabled=True)
        self.assertEqual(directory.stat().st_mode & 0o777, 0o750)
        self.assertNotIn("install -d", upgrade)
        self.assertNotIn("deb-systemd-helper enable", upgrade)
        self.assertIn("deb-systemd-helper update-state coppad.service", upgrade)
        self.assertNotIn("deb-systemd-invoke", upgrade)
        self.assertNotIn("Coppa first run", upgrade)

    def test_deb_remove_reloads_and_purge_unmasks(self) -> None:
        _, removed = self.sandbox_script("postrm", "remove")
        self.assertIn("systemctl daemon-reload", removed)
        _, purged = self.sandbox_script("postrm", "purge")
        self.assertIn("deb-systemd-helper purge coppad.service", purged)
        self.assertIn("deb-systemd-helper unmask coppad.service", purged)

    def test_deb_build_step_pins_the_commit_epoch(self) -> None:
        # Without SOURCE_DATE_EPOCH the Debian build falls back to the wall
        # clock and candidate digests vary between otherwise identical builds.
        workflow = WORKFLOW.read_text()
        step = workflow.split("Build Debian candidate", 1)[1].split("- name:", 1)[0]
        self.assertIn("SOURCE_DATE_EPOCH", step)

    def test_deb_upgrade_remove_and_purge(self) -> None:
        scripts = REPO_ROOT / "tools/release/debian"
        postinst = (scripts / "postinst").read_text()
        self.assertIn("systemctl is-active --quiet", postinst)
        self.assertIn("systemctl is-enabled --quiet", postinst)
        self.assertIn("deb-systemd-invoke restart", postinst)
        self.assertIn("[ \"$1\" = purge ]", (scripts / "postrm").read_text())
        self.assertNotIn("/etc/coppa/coppad.toml", (scripts / "postrm").read_text())
        root, _ = self.sandbox_script("postinst", "configure")
        managed = root / "state/coppad.toml"
        managed.parent.mkdir(exist_ok=True)
        managed.write_text("station data")
        admin = root / "etc/coppa/coppad.toml"
        admin.write_text("admin data")
        _, stopped = self.sandbox_script("postinst", "configure", "0.16.0", disabled=True)
        self.assertNotIn("deb-systemd-invoke restart", stopped)
        _, running = self.sandbox_script("postinst", "configure", "0.16.0")
        self.assertIn("deb-systemd-invoke restart", running)
        self.sandbox_script("prerm", "remove")
        self.sandbox_script("postrm", "remove")
        self.assertTrue(managed.exists())
        self.assertTrue((root / "etc/coppa/setup-token").exists())
        self.sandbox_script("postrm", "purge")
        self.assertFalse(managed.exists())
        self.assertFalse((root / "etc/coppa/setup-token").exists())
        self.assertTrue(admin.exists())

    def test_deb_rehearsal_artifacts_are_separate_from_publish(self) -> None:
        workflow = WORKFLOW.read_text()
        self.assertIn("debs-${{ matrix.deb_arch }}", workflow)
        self.assertIn("name: dist-${{ matrix.target }}", workflow)
        self.assertIn("Exactly the ten archives", workflow)

    def test_deb_preserves_preexisting_token_on_purge(self) -> None:
        root = self.tmp / "sandbox"
        directory = root / "etc/coppa"
        directory.mkdir(parents=True)
        token = directory / "setup-token"
        token.write_text("operator-owned-token")
        self.sandbox_script("postinst", "configure")
        self.sandbox_script("postrm", "purge")
        self.assertEqual(token.read_text(), "operator-owned-token")

    def test_deb_rejects_manual_unit_before_install(self) -> None:
        root = self.tmp / "manual-unit"
        root.mkdir()
        unit = root / "coppad.service"
        unit.symlink_to("/tmp/operator-coppad.service")
        source = (REPO_ROOT / "tools/release/debian/preinst").read_text()
        script = self.tmp / "preinst"
        script.write_text(source.replace("/etc/systemd/system", str(root)))
        result = subprocess.run(["sh", str(script), "install"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("manual coppad.service", result.stderr)


class ImagePackageVersions(unittest.TestCase):
    """COP-176: the image packages name the release version in three more
    places. RELEASING.md step 2 updates them with the README install table."""

    def readme_version(self):
        text = (REPO_ROOT / "README.md").read_text(encoding="utf-8")
        match = re.search(r"\| `coppa-(\d+\.\d+\.\d+)-armv7-unknown-linux-gnueabihf\.tar\.gz` \|", text)
        self.assertIsNotNone(match, "README install table must name the armv7 asset")
        return match.group(1)

    def test_package_versions_follow_the_install_docs(self):
        version = self.readme_version()
        digipi = (REPO_ROOT / "docs/tutorials/digipi.md").read_text(encoding="utf-8")
        self.assertRegex(digipi, rf"(?m)^v={re.escape(version)};")
        self.assertEqual(
            sorted(set(re.findall(r"\bv=(\d+\.\d+\.\d+)", digipi))),
            [version],
            "every v= line of docs/tutorials/digipi.md must name the README version",
        )
        x6100 = (REPO_ROOT / "docs/tutorials/x6100.md").read_text(encoding="utf-8")
        self.assertIn(version, x6100)
        stale = {
            v
            for v in re.findall(r"coppa-(\d+\.\d+\.\d+)-armv7", x6100)
            + re.findall(r"COPPA_VERSION = (\d+\.\d+\.\d+)", x6100)
            if v != version
        }
        self.assertEqual(stale, set(), "docs/tutorials/x6100.md names another version")
        mk = (REPO_ROOT / "contrib/buildroot/package/coppa/coppa.mk").read_text(encoding="utf-8")
        self.assertRegex(mk, rf"(?m)^COPPA_VERSION = {re.escape(version)}$")
        releasing = (REPO_ROOT / "docs/RELEASING.md").read_text(encoding="utf-8")
        step2 = releasing.split("2. **Update the version in the install docs**", 1)[1].split("\n3. ", 1)[0]
        for path in (
            "contrib/buildroot/package/coppa/coppa.mk",
            "docs/tutorials/digipi.md",
            "docs/tutorials/x6100.md",
        ):
            self.assertIn(path, step2, f"docs/RELEASING.md step 2 must name {path}")
