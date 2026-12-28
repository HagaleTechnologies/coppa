#!/usr/bin/env python3
"""Release tooling for coppa (COP-47; mobile libraries COP-171).

Used by .github/workflows/release.yml and tested by test_release.py.
Standard library only (Python 3.11+ for tomllib).

Subcommands:
  version      print the workspace version; optionally check a release tag
  asset-name   print the archive name for a version and target (--dev: the
               developer archive, Linux targets only; --mobile: the iOS or
               Android library, COP-171)
  assets       print every archive name a release publishes (ten), sorted
  package      build one release archive from two binaries and the repo docs
  package-dev  build one developer archive (COP-277) from a C library prefix
               that `tools/ffi/install.sh --relocatable` staged
  package-android  build the Android AAR (COP-171) from the libraries that
               tools/ffi/package-android.sh staged
  package-ios  zip the CoppaFFI.xcframework that tools/ffi/package-ios.sh
               assembled (COP-171)
  deb          build a Debian package candidate
  sums         write SHA256SUMS for the archives in a directory
  notes        render the release notes template
  buildroot-hash
               print the X6100 Buildroot package's coppa.hash from the
               published armv7 release archive (COP-176)

The asset names and the archive layout are a public contract: the
[package.metadata.binstall] blocks in crates/coppa-cli and crates/coppa-daemon
point at them, and cargo-binstall applies main's metadata to every older
version a user pins. See docs/RELEASING.md before changing either.
"""

from __future__ import annotations

import argparse
import shutil
import tempfile
import gzip
import hashlib
import io
import os
import re
import subprocess
import sys
import tarfile
import time
import tomllib
import zipfile
from collections.abc import Sequence
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
NOTES_TEMPLATE = Path(__file__).resolve().parent / "notes.md"

REPOSITORY = "https://github.com/HagaleTechnologies/coppa"

# The five release targets, in the order the release page lists them.
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "armv7-unknown-linux-gnueabihf",
    "x86_64-pc-windows-msvc",
    "universal-apple-darwin",
)
WINDOWS_TARGET = "x86_64-pc-windows-msvc"

# The Linux release targets: the developer archives (COP-277) and the Debian
# candidates are built for these three only.
LINUX_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "armv7-unknown-linux-gnueabihf",
)

# The mobile C libraries (COP-171): an Android AAR and an iOS XCFramework zip.
MOBILE_PLATFORMS = ("android", "ios")
ANDROID_ABIS = ("arm64-v8a", "x86_64")
ANDROID_LIB = "libcoppa_ffi.so"
ANDROID_PACKAGE = "io.github.hagaletechnologies.coppa.ffi"
ANDROID_MIN_SDK = 24
ANDROID_MANIFEST = (
    '<?xml version="1.0" encoding="utf-8"?>\n'
    '<manifest xmlns:android="http://schemas.android.com/apk/res/android"\n'
    f'    package="{ANDROID_PACKAGE}">\n'
    f'    <uses-sdk android:minSdkVersion="{ANDROID_MIN_SDK}" />\n'
    "</manifest>\n"
)
JAR_MANIFEST = "Manifest-Version: 1.0\r\nCreated-By: coppa release.py\r\n\r\n"
XCFRAMEWORK_DIR = "CoppaFFI.xcframework"
XCFRAMEWORK_SLICES = ("ios-arm64", "ios-arm64-simulator")

# The binaries every archive carries: the CLI and the daemon.
BINARIES = ("coppa", "coppad")

# Repository files copied into every archive, by their path in the archive
# (which is also their path in the repository).
DOC_FILES = (
    "README.md",
    "LICENSE-APACHE",
    "LICENSE-MIT",
    "coppad.toml.example",
    "contrib/README.md",
    "contrib/coppad.service",
    "contrib/coppad@.service",
    "contrib/io.github.hagaletechnologies.coppad.plist",
)
# COP-176: the DigiPi package, copied into the three Linux archives only, by
# path in the archive and mode. contrib/digipi/install.sh installs it from an
# extracted archive.
LINUX_DOC_FILES = (
    ("contrib/digipi/README.md", 0o644),
    ("contrib/digipi/coppa.service", 0o644),
    ("contrib/digipi/coppa.sh", 0o755),
    ("contrib/digipi/coppad.toml.template", 0o644),
    ("contrib/digipi/install.sh", 0o755),
)
NOTICES_NAME = "THIRD-PARTY-LICENSES.txt"

# The developer archive (COP-277): the C library prefix that
# tools/ffi/install.sh --relocatable stages, plus the licences and notices.
LICENSE_FILES = ("LICENSE-APACHE", "LICENSE-MIT")
DEV_HEADER = "include/coppa/coppa.h"
DEV_STATIC_LIB = "lib/libcoppa_ffi.a"
DEV_PC = "lib/pkgconfig/coppa.pc"
DEV_PC_PREFIX = "prefix=${pcfiledir}/../.."
ABI_DEFINE_RE = {
    part: re.compile(rf"^#define COPPA_ABI_VERSION_{part} ([0-9]+)$", re.MULTILINE)
    for part in ("MAJOR", "MINOR")
}

# coppa stays pre-1.0 (ticket COP-47, comment 2 and comment 3).
TAG_RE = re.compile(r"^v0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
VERSION_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
PLACEHOLDER_RE = re.compile(r"\{[A-Za-z_][A-Za-z0-9_-]*\}")

FIRST_RELEASE_PARAGRAPH = (
    "This is the first tagged release. The full history is at\n"
    f"{REPOSITORY}/commits/v{{version}}\n"
)


class ReleaseError(Exception):
    """A check failed. `code` is the process exit status."""

    def __init__(self, message: str, code: int = 1) -> None:
        super().__init__(message)
        self.code = code


def binary_ext(target: str) -> str:
    return ".exe" if target == WINDOWS_TARGET else ""


def archive_suffix(target: str) -> str:
    return ".zip" if target == WINDOWS_TARGET else ".tar.gz"


def check_target(target: str) -> None:
    if target not in TARGETS:
        raise ReleaseError(f"unknown target {target}; release targets are: {', '.join(TARGETS)}")


def check_version_string(version: str) -> None:
    if not VERSION_RE.match(version):
        raise ReleaseError(f"version {version!r} is not MAJOR.MINOR.PATCH")


def top_dir(version: str, target: str) -> str:
    return f"coppa-{version}-{target}"


def asset_name(version: str, target: str) -> str:
    check_version_string(version)
    check_target(target)
    return f"{top_dir(version, target)}{archive_suffix(target)}"


def archive_members(version: str, target: str) -> list[str]:
    """Every file path in the archive, below the top directory, sorted."""
    ext = binary_ext(target)
    names = [f"{b}{ext}" for b in BINARIES] + list(DOC_FILES) + [NOTICES_NAME]
    names += [rel for rel, _ in linux_doc_files(target)]
    return sorted(names)


def linux_doc_files(target: str) -> tuple[tuple[str, int], ...]:
    """The DigiPi files (path, mode) an archive for `target` carries: all of
    them for a Linux target, none for Windows or macOS."""
    return LINUX_DOC_FILES if target in LINUX_TARGETS else ()


def check_dev_target(target: str) -> None:
    if target not in LINUX_TARGETS:
        raise ReleaseError(
            "developer archives are built for Linux targets only: " + ", ".join(LINUX_TARGETS)
        )


def dev_top_dir(version: str, target: str) -> str:
    return f"coppa-dev-{version}-{target}"


def dev_asset_name(version: str, target: str) -> str:
    check_version_string(version)
    check_dev_target(target)
    return f"{dev_top_dir(version, target)}.tar.gz"


def check_mobile_platform(platform: str) -> None:
    if platform not in MOBILE_PLATFORMS:
        raise ReleaseError("mobile assets are built for: " + ", ".join(MOBILE_PLATFORMS))


def mobile_asset_name(version: str, platform: str) -> str:
    """The iOS XCFramework zip or the Android AAR (COP-171)."""
    check_version_string(version)
    check_mobile_platform(platform)
    suffix = "android.aar" if platform == "android" else "ios.xcframework.zip"
    return f"coppa-ffi-{version}-{suffix}"


def all_asset_names(version: str) -> list[str]:
    """Every archive a release publishes: five program archives, three developer
    archives and two mobile libraries (ten)."""
    names = [asset_name(version, t) for t in TARGETS]
    names += [dev_asset_name(version, t) for t in LINUX_TARGETS]
    names += [mobile_asset_name(version, p) for p in MOBILE_PLATFORMS]
    return sorted(names)


def dev_shared_lib(abi_major: int, abi_minor: int) -> str:
    return f"lib/libcoppa_ffi.so.{abi_major}.{abi_minor}"


def dev_links(abi_major: int, abi_minor: int) -> list[tuple[str, str]]:
    """(link path below the top directory, relative link target), sorted."""
    return [
        ("lib/libcoppa_ffi.so", f"libcoppa_ffi.so.{abi_major}"),
        (f"lib/libcoppa_ffi.so.{abi_major}", f"libcoppa_ffi.so.{abi_major}.{abi_minor}"),
    ]


def dev_stage_files(abi_major: int, abi_minor: int) -> list[str]:
    """The regular files tools/ffi/install.sh puts under its prefix, sorted."""
    return sorted([DEV_HEADER, DEV_STATIC_LIB, dev_shared_lib(abi_major, abi_minor), DEV_PC])


def dev_archive_members(abi_major: int, abi_minor: int) -> list[str]:
    """Every file and link in the developer archive, below the top directory, sorted."""
    names = list(LICENSE_FILES) + [NOTICES_NAME] + dev_stage_files(abi_major, abi_minor)
    names += [name for name, _ in dev_links(abi_major, abi_minor)]
    return sorted(names)


# ---------------------------------------------------------------- version


def read_version(manifest: Path) -> str:
    try:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise ReleaseError(f"{manifest} not found") from None
    workspace = data.get("workspace", {}).get("package", {}).get("version")
    package = data.get("package", {}).get("version")
    if not isinstance(workspace, str):
        raise ReleaseError(f"{manifest} has no [workspace.package] version")
    if not isinstance(package, str):
        raise ReleaseError(f"{manifest} has no [package] version")
    if workspace != package:
        raise ReleaseError(
            f"{manifest}: [workspace.package] version {workspace} and "
            f"[package] version {package} disagree"
        )
    return workspace


def git(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=False,
    )


def check_tag(version: str, tag: str) -> None:
    if not TAG_RE.match(tag):
        raise ReleaseError(f"tag {tag}: release tags look like v0.MINOR.PATCH; coppa stays pre-1.0")
    if tag != f"v{version}":
        raise ReleaseError(f"tag {tag} does not match Cargo.toml version {version}")


def check_on_main(repo: Path, tag: str, main_ref: str) -> None:
    tag_commit = git(repo, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}")
    if tag_commit.returncode != 0:
        raise ReleaseError(f"cannot judge whether {tag} is on {main_ref}: tag {tag} not found", 2)
    main_commit = git(repo, "rev-parse", "--verify", "--quiet", f"{main_ref}^{{commit}}")
    if main_commit.returncode != 0:
        raise ReleaseError(
            f"cannot judge whether {tag} is on {main_ref}: {main_ref} not found "
            "(fetch it with full history first)",
            2,
        )
    sha = tag_commit.stdout.strip()
    ancestor = git(repo, "merge-base", "--is-ancestor", sha, main_commit.stdout.strip())
    if ancestor.returncode == 1:
        raise ReleaseError(f"tag {tag} points at {sha}, which is not on {main_ref}")
    if ancestor.returncode != 0:
        raise ReleaseError(
            f"cannot judge whether {tag} is on {main_ref}: {ancestor.stderr.strip()}", 2
        )


def cmd_version(args: argparse.Namespace) -> None:
    manifest = Path(args.manifest).resolve()
    version = read_version(manifest)
    if args.require_on_main and not args.tag:
        raise ReleaseError("--require-on-main needs --tag")
    if args.tag:
        check_tag(version, args.tag)
        if args.require_on_main:
            check_on_main(manifest.parent, args.tag, args.require_on_main)
    print(version)


# ---------------------------------------------------------------- asset-name


def cmd_asset_name(args: argparse.Namespace) -> None:
    if args.mobile is not None:
        if args.target is not None or args.dev:
            raise ReleaseError("use --mobile without --target or --dev")
        print(mobile_asset_name(args.version, args.mobile))
    elif args.target is None:
        raise ReleaseError("asset-name needs --target or --mobile")
    elif args.dev:
        print(dev_asset_name(args.version, args.target))
    else:
        print(asset_name(args.version, args.target))


def cmd_assets(args: argparse.Namespace) -> None:
    for name in all_asset_names(args.version):
        print(name)


# ---------------------------------------------------------------- package


def source_date_epoch() -> int:
    raw = os.environ.get("SOURCE_DATE_EPOCH")
    if raw is None or raw == "":
        return int(time.time())
    try:
        value = int(raw)
    except ValueError:
        raise ReleaseError(f"SOURCE_DATE_EPOCH={raw!r} is not an integer") from None
    if value < 0:
        raise ReleaseError(f"SOURCE_DATE_EPOCH={raw!r} is negative")
    return value


def collect_inputs(
    version: str, target: str, bin_dir: Path, notices: Path, repo_root: Path
) -> list[tuple[str, Path, int]]:
    """(path in archive below the top dir, source file, mode), sorted by path."""
    ext = binary_ext(target)
    inputs: list[tuple[str, Path, int]] = []
    for b in BINARIES:
        inputs.append((f"{b}{ext}", bin_dir / f"{b}{ext}", 0o755))
    for rel in DOC_FILES:
        inputs.append((rel, repo_root / rel, 0o644))
    for rel, mode in linux_doc_files(target):
        inputs.append((rel, repo_root / rel, mode))
    inputs.append((NOTICES_NAME, notices, 0o644))
    missing = [str(src) for _, src, _ in inputs if not src.is_file()]
    if missing:
        raise ReleaseError("missing archive input: " + ", ".join(missing))
    inputs.sort(key=lambda item: item[0])
    assert [name for name, _, _ in inputs] == archive_members(version, target)
    return inputs


def write_tar_gz(
    path: Path,
    root: str,
    inputs: list[tuple[str, Path, int]],
    mtime: int,
    links: Sequence[tuple[str, str]] = (),
) -> None:
    """Regular files from `inputs` and symlinks from `links` (path, relative
    target), merged in name order below the top directory `root`."""
    def info(name: str, mode: int, size: int, kind: bytes) -> tarfile.TarInfo:
        ti = tarfile.TarInfo(name)
        ti.mode = mode
        ti.size = size
        ti.mtime = mtime
        ti.uid = ti.gid = 0
        ti.uname = ti.gname = ""
        ti.type = kind
        return ti

    entries: list[tuple[str, Path | None, int, str]] = [
        (name, src, mode, "") for name, src, mode in inputs
    ]
    entries += [(name, None, 0o777, target) for name, target in links]
    entries.sort(key=lambda entry: entry[0])

    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as tar:
        tar.addfile(info(f"{root}/", 0o755, 0, tarfile.DIRTYPE))
        for name, src, mode, link_target in entries:
            if src is None:
                ti = info(f"{root}/{name}", mode, 0, tarfile.SYMTYPE)
                ti.linkname = link_target
                tar.addfile(ti)
                continue
            data = src.read_bytes()
            tar.addfile(info(f"{root}/{name}", mode, len(data), tarfile.REGTYPE), io.BytesIO(data))
    with path.open("wb") as raw, gzip.GzipFile(
        filename="", mode="wb", fileobj=raw, mtime=mtime, compresslevel=9
    ) as gz:
        gz.write(buf.getvalue())


def write_zip(path: Path, root: str, inputs: list[tuple[str, Path, int]], mtime: int) -> None:
    # ZIP timestamps start in 1980 and have two-second resolution.
    stamp = time.gmtime(max(mtime, 315532800))
    date_time = (stamp.tm_year, stamp.tm_mon, stamp.tm_mday, stamp.tm_hour, stamp.tm_min,
                 stamp.tm_sec - stamp.tm_sec % 2)

    def info(name: str, mode: int) -> zipfile.ZipInfo:
        zi = zipfile.ZipInfo(name, date_time=date_time)
        zi.create_system = 3  # Unix, so the mode bits below are honoured.
        zi.external_attr = mode << 16
        zi.compress_type = zipfile.ZIP_DEFLATED
        return zi

    with zipfile.ZipFile(path, "w") as zf:
        top = info(f"{root}/", 0o40755)
        top.external_attr |= 0x10  # MS-DOS directory flag
        top.compress_type = zipfile.ZIP_STORED
        zf.writestr(top, b"")
        for name, src, mode in inputs:
            zf.writestr(info(f"{root}/{name}", 0o100000 | mode), src.read_bytes())


def cmd_package(args: argparse.Namespace) -> None:
    name = asset_name(args.version, args.target)
    inputs = collect_inputs(
        args.version, args.target, Path(args.bin_dir), Path(args.notices), Path(args.repo_root)
    )
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    path = out / name
    root = top_dir(args.version, args.target)
    mtime = source_date_epoch()
    if args.target == WINDOWS_TARGET:
        write_zip(path, root, inputs, mtime)
    else:
        write_tar_gz(path, root, inputs, mtime)
    print(path)


# ---------------------------------------------------------------- package-dev


def read_abi(header: Path) -> tuple[int, int]:
    """COPPA_ABI_VERSION_MAJOR and _MINOR from a coppa.h, as install.sh reads them."""
    try:
        text = header.read_text(encoding="utf-8")
    except FileNotFoundError:
        raise ReleaseError(f"{header} is missing") from None
    values = []
    for part, pattern in ABI_DEFINE_RE.items():
        found = pattern.findall(text)
        if len(found) != 1:
            raise ReleaseError(
                f"{header} has {len(found)} '#define COPPA_ABI_VERSION_{part} N' lines, expected 1"
            )
        values.append(int(found[0]))
    return values[0], values[1]


def check_dev_stage(stage: Path, version: str) -> tuple[int, int]:
    """Check a prefix staged by `tools/ffi/install.sh --relocatable`; return the ABI."""
    if not stage.is_dir():
        raise ReleaseError(f"stage {stage} is not a directory")
    major, minor = read_abi(stage / DEV_HEADER)
    want_files = set(dev_stage_files(major, minor))
    want_links = dict(dev_links(major, minor))
    want_dirs = {"include", "include/coppa", "lib", "lib/pkgconfig"}
    files: set[str] = set()
    links: dict[str, str] = {}
    other: list[str] = []
    for path in sorted(stage.rglob("*")):
        rel = path.relative_to(stage).as_posix()
        if path.is_symlink():
            links[rel] = os.readlink(path)
        elif path.is_dir():
            if rel not in want_dirs:
                other.append(rel + "/")
        elif path.is_file():
            files.add(rel)
        else:
            other.append(rel)
    problems = []
    missing = sorted((want_files - files) | (set(want_links) - set(links)))
    extra = sorted((files - want_files) | (set(links) - set(want_links)) | set(other))
    if missing:
        problems.append("missing " + ", ".join(missing))
    if extra:
        problems.append("unexpected " + ", ".join(extra))
    for name, target in want_links.items():
        if name in links and links[name] != target:
            problems.append(f"{name} points at {links[name]}, expected {target}")
    if problems:
        raise ReleaseError(
            f"stage {stage} is not a tools/ffi/install.sh prefix for C ABI {major}.{minor}: "
            + "; ".join(problems)
        )
    lines = (stage / DEV_PC).read_text(encoding="utf-8").splitlines()
    if not lines or lines[0] != DEV_PC_PREFIX:
        first = lines[0] if lines else ""
        raise ReleaseError(
            f"{stage / DEV_PC} starts with {first!r}, expected {DEV_PC_PREFIX!r}; "
            "stage it with tools/ffi/install.sh --relocatable"
        )
    pc_versions = [line.split(":", 1)[1].strip() for line in lines if line.startswith("Version:")]
    if pc_versions != [version]:
        raise ReleaseError(f"{stage / DEV_PC} says Version {pc_versions}, expected {version}")
    private = [line.split(":", 1)[1].strip() for line in lines if line.startswith("Libs.private:")]
    if len(private) != 1 or not private[0]:
        raise ReleaseError(f"{stage / DEV_PC} has no Libs.private flags")
    return major, minor


def cmd_package_dev(args: argparse.Namespace) -> None:
    name = dev_asset_name(args.version, args.target)
    stage = Path(args.stage)
    major, minor = check_dev_stage(stage, args.version)
    repo_root = Path(args.repo_root)
    shared = dev_shared_lib(major, minor)
    inputs: list[tuple[str, Path, int]] = [
        (rel, stage / rel, 0o755 if rel == shared else 0o644)
        for rel in dev_stage_files(major, minor)
    ]
    inputs += [(rel, repo_root / rel, 0o644) for rel in LICENSE_FILES]
    inputs.append((NOTICES_NAME, Path(args.notices), 0o644))
    missing = [str(src) for _, src, _ in inputs if not src.is_file()]
    if missing:
        raise ReleaseError("missing archive input: " + ", ".join(missing))
    inputs.sort(key=lambda item: item[0])
    links = dev_links(major, minor)
    assert sorted([n for n, _, _ in inputs] + [n for n, _ in links]) == dev_archive_members(major, minor)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    path = out / name
    write_tar_gz(path, dev_top_dir(args.version, args.target), inputs, source_date_epoch(), links)
    print(path)


# ---------------------------------------------------------------- mobile (COP-171)


def zip_date_time(mtime: int) -> tuple[int, int, int, int, int, int]:
    # ZIP timestamps start in 1980 and have two-second resolution.
    stamp = time.gmtime(max(mtime, 315532800))
    return (stamp.tm_year, stamp.tm_mon, stamp.tm_mday, stamp.tm_hour, stamp.tm_min,
            stamp.tm_sec - stamp.tm_sec % 2)


def write_entries_zip(path: Path, entries: Sequence[tuple[str, bytes | None, int]],
                      mtime: int) -> None:
    """A reproducible zip: `entries` are (name, data, mode), with data None for
    a directory (its name ends in /). Written in tree order (a directory, then
    what it holds), every timestamp from `mtime`, Unix modes kept."""
    date_time = zip_date_time(mtime)
    with zipfile.ZipFile(path, "w") as zf:
        for name, data, mode in sorted(entries, key=lambda entry: entry[0].split("/")):
            zi = zipfile.ZipInfo(name, date_time=date_time)
            zi.create_system = 3  # Unix, so the mode bits below are honoured.
            if data is None:
                zi.external_attr = ((0o040000 | mode) << 16) | 0x10  # MS-DOS directory flag
                zi.compress_type = zipfile.ZIP_STORED
                zf.writestr(zi, b"")
            else:
                zi.external_attr = (0o100000 | mode) << 16
                zi.compress_type = zipfile.ZIP_DEFLATED
                zf.writestr(zi, data)


def zip_bytes(entries: Sequence[tuple[str, bytes | None, int]], mtime: int) -> bytes:
    with tempfile.TemporaryDirectory(prefix="coppa-zip-") as tmp:
        path = Path(tmp) / "out.zip"
        write_entries_zip(path, entries, mtime)
        return path.read_bytes()


def licence_inputs(repo_root: Path, notices: Path) -> list[tuple[str, Path]]:
    inputs = [(name, repo_root / name) for name in LICENSE_FILES]
    inputs.append((NOTICES_NAME, notices))
    missing = [str(src) for _, src in inputs if not src.is_file()]
    if missing:
        raise ReleaseError("missing archive input: " + ", ".join(missing))
    return inputs


def check_android_stage(stage: Path) -> None:
    """The stage holds exactly <abi>/libcoppa_ffi.so for each Android ABI."""
    if not stage.is_dir():
        raise ReleaseError(f"stage {stage} is not a directory")
    want = {f"{abi}/{ANDROID_LIB}" for abi in ANDROID_ABIS}
    found: set[str] = set()
    other: list[str] = []
    for path in sorted(stage.rglob("*")):
        rel = path.relative_to(stage).as_posix()
        if path.is_symlink():
            other.append(rel)
        elif path.is_dir():
            if rel not in ANDROID_ABIS:
                other.append(rel + "/")
        elif path.is_file():
            found.add(rel)
        else:
            other.append(rel)
    problems = []
    missing = sorted(want - found)
    extra = sorted((found - want) | set(other))
    if missing:
        problems.append("missing " + ", ".join(missing))
    if extra:
        problems.append("unexpected " + ", ".join(extra))
    if problems:
        raise ReleaseError(
            f"stage {stage} is not a tools/ffi/package-android.sh stage: " + "; ".join(problems)
        )


def cmd_package_android(args: argparse.Namespace) -> None:
    name = mobile_asset_name(args.version, "android")
    stage = Path(args.jni)
    check_android_stage(stage)
    licences = licence_inputs(Path(args.repo_root), Path(args.notices))
    mtime = source_date_epoch()
    classes = zip_bytes([("META-INF/MANIFEST.MF", JAR_MANIFEST.encode("ascii"), 0o644)], mtime)
    entries: list[tuple[str, bytes | None, int]] = [
        ("AndroidManifest.xml", ANDROID_MANIFEST.encode("utf-8"), 0o644),
        ("R.txt", b"", 0o644),
        ("classes.jar", classes, 0o644),
    ]
    entries += [(f"META-INF/{rel}", src.read_bytes(), 0o644) for rel, src in licences]
    entries += [(f"jni/{abi}/{ANDROID_LIB}", (stage / abi / ANDROID_LIB).read_bytes(), 0o755)
                for abi in ANDROID_ABIS]
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    path = out / name
    write_entries_zip(path, entries, mtime)
    print(path)


def check_xcframework_dir(framework: Path) -> list[Path]:
    """The framework's files and directories, below it, sorted; refuses anything
    but Info.plist and the two slice directories at the top."""
    if framework.name != XCFRAMEWORK_DIR:
        raise ReleaseError(f"{framework} is not named {XCFRAMEWORK_DIR}")
    if not framework.is_dir():
        raise ReleaseError(f"{framework} is not a directory")
    if not (framework / "Info.plist").is_file():
        raise ReleaseError(f"{framework} has no Info.plist")
    top = sorted(p.name for p in framework.iterdir())
    want = sorted(["Info.plist", *XCFRAMEWORK_SLICES])
    if top != want:
        raise ReleaseError(f"{framework} holds {top}, expected {want}")
    paths = sorted(framework.rglob("*"))
    links = [p.relative_to(framework).as_posix() for p in paths if p.is_symlink()]
    if links:
        raise ReleaseError(f"{framework} holds symbolic links: {', '.join(links)}")
    return paths


def cmd_package_ios(args: argparse.Namespace) -> None:
    name = mobile_asset_name(args.version, "ios")
    framework = Path(args.xcframework)
    paths = check_xcframework_dir(framework)
    licences = licence_inputs(Path(args.repo_root), Path(args.notices))
    entries: list[tuple[str, bytes | None, int]] = [(f"{XCFRAMEWORK_DIR}/", None, 0o755)]
    for path in paths:
        rel = f"{XCFRAMEWORK_DIR}/{path.relative_to(framework).as_posix()}"
        if path.is_dir():
            entries.append((rel + "/", None, 0o755))
        else:
            entries.append((rel, path.read_bytes(), 0o644))
    entries += [(f"{XCFRAMEWORK_DIR}/{rel}", src.read_bytes(), 0o644) for rel, src in licences]
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    path = out / name
    write_entries_zip(path, entries, source_date_epoch())
    print(path)


# ---------------------------------------------------------------- Debian candidate

DEB_ARCH = dict(zip(LINUX_TARGETS, ("amd64", "arm64", "armhf")))


def cmd_deb(args: argparse.Namespace) -> None:
    check_version_string(args.version)
    if args.target not in DEB_ARCH:
        raise ReleaseError("Debian packages require a Linux release target")
    root = Path(args.repo_root)
    binary_dir = Path(args.bin_dir)
    notices = Path(args.notices)
    required = [binary_dir / name for name in BINARIES] + [
        notices, root / "LICENSE-APACHE", root / "LICENSE-MIT",
        root / "coppad.toml.example",
    ] + [root / "tools" / "release" / "debian" / name for name in
         ("coppad.service", "preinst", "postinst", "prerm", "postrm")]
    for path in required:
        if not path.is_file():
            raise ReleaseError(f"required Debian input missing: {path}")
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    arch = DEB_ARCH[args.target]
    with tempfile.TemporaryDirectory(prefix="coppa-deb-") as tmp:
        stage = Path(tmp)
        def copy(src: Path, dest: str, mode: int) -> None:
            path = stage / dest
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, path)
            path.chmod(mode)
        for name in BINARIES:
            copy(binary_dir / name, f"usr/bin/{name}", 0o755)
        for name in ("LICENSE-APACHE", "LICENSE-MIT"):
            copy(root / name, f"usr/share/doc/coppa/{name}", 0o644)
        copy(notices, "usr/share/doc/coppa/THIRD-PARTY-LICENSES.txt", 0o644)
        copy(root / "coppad.toml.example", "usr/share/doc/coppa/coppad.toml.example", 0o644)
        debian = root / "tools" / "release" / "debian"
        copy(debian / "coppad.service", "lib/systemd/system/coppad.service", 0o644)
        for name in ("preinst", "postinst", "prerm", "postrm"):
            copy(debian / name, f"DEBIAN/{name}", 0o755)
        control = stage / "DEBIAN/control"
        control.write_text(
            f"Package: coppa\nVersion: {args.version}\nArchitecture: {arch}\n"
            "Section: hamradio\nPriority: optional\n"
            f"Homepage: {REPOSITORY}\n"
            "Maintainer: Tony Hagale <tony@hagale.net>\n"
            "Depends: libc6 (>= 2.31), libasound2t64 | libasound2, adduser, "
            "init-system-helpers, openssl, systemd (>= 247)\n"
            "Description: Coppa digital modem appliance\n"
            " Coppa OFDM modem daemon and command line tools.\n", encoding="utf-8")
        epoch = source_date_epoch()
        for path in stage.rglob("*"):
            os.utime(path, (epoch, epoch), follow_symlinks=False)
        dest = out / f"coppa_{args.version}_{arch}.deb"
        result = subprocess.run(["dpkg-deb", "--build", "--root-owner-group",
                                 "-Zgzip", str(stage), str(dest)], capture_output=True, text=True)
        if result.returncode:
            raise ReleaseError(result.stderr.strip() or "dpkg-deb failed")
    print(dest)


# ---------------------------------------------------------------- sums


def is_archive(name: str) -> bool:
    return name.startswith("coppa-") and name.endswith((".tar.gz", ".zip", ".aar"))


def cmd_sums(args: argparse.Namespace) -> None:
    directory = Path(args.dir)
    names = sorted(p.name for p in directory.iterdir() if p.is_file() and is_archive(p.name))
    if not names:
        raise ReleaseError(f"no coppa-*.tar.gz, coppa-*.zip or coppa-*.aar archives in {directory}")
    lines = []
    for name in names:
        digest = hashlib.sha256((directory / name).read_bytes()).hexdigest()
        lines.append(f"{digest}  {name}\n")
    (directory / "SHA256SUMS").write_text("".join(lines), encoding="utf-8")
    sys.stdout.write("".join(lines))


# ---------------------------------------------------------------- notes


def render_notes(version: str, first: bool, template: Path = NOTES_TEMPLATE) -> str:
    check_version_string(version)
    text = template.read_text(encoding="utf-8")
    if first:
        text = text.rstrip("\n") + "\n\n" + FIRST_RELEASE_PARAGRAPH
    text = text.replace("{version}", version)
    left = sorted(set(PLACEHOLDER_RE.findall(text)))
    if left:
        raise ReleaseError(f"{template}: unfilled placeholders: {', '.join(left)}")
    return text


def cmd_notes(args: argparse.Namespace) -> None:
    sys.stdout.write(render_notes(args.version, args.first, Path(args.template)))


# ---------------------------------------------------------------- buildroot-hash

# COP-176: the X6100 Buildroot package (contrib/buildroot/package/coppa/)
# installs this target's release archive, and its coppa.hash needs the
# archive's sha256 and the licence files' sha256, which exist only once the
# release does.
BUILDROOT_TARGET = "armv7-unknown-linux-gnueabihf"
BUILDROOT_LICENSE_FILES = ("LICENSE-MIT", "LICENSE-APACHE", NOTICES_NAME)
BUILDROOT_ARCHIVE_RE = re.compile(
    r"^coppa-((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))-"
    + re.escape(BUILDROOT_TARGET)
    + re.escape(archive_suffix(BUILDROOT_TARGET))
    + "$"
)


def buildroot_hash(archive: Path) -> str:
    """The Buildroot `.hash` file for the X6100 package, from the published
    armv7 archive: its own sha256, then each licence file's sha256 read from
    inside it."""
    match = BUILDROOT_ARCHIVE_RE.match(archive.name)
    if match is None or asset_name(match.group(1), BUILDROOT_TARGET) != archive.name:
        raise ReleaseError(
            f"buildroot-hash: {archive.name} is not the {BUILDROOT_TARGET} release archive; "
            "the X6100 package uses that one"
        )
    root = top_dir(match.group(1), BUILDROOT_TARGET)
    try:
        lines = [
            "# Computed by tools/release/release.py buildroot-hash from the published release archive",
            f"sha256  {hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}",
        ]
        with tarfile.open(archive, "r:gz") as tar:
            for rel in BUILDROOT_LICENSE_FILES:
                try:
                    member = tar.getmember(f"{root}/{rel}")
                except KeyError:
                    raise ReleaseError(f"buildroot-hash: {archive.name} has no {root}/{rel}") from None
                data = tar.extractfile(member)
                if data is None:
                    raise ReleaseError(f"buildroot-hash: {root}/{rel} in {archive.name} is not a file")
                lines.append(f"sha256  {hashlib.sha256(data.read()).hexdigest()}  {rel}")
    except (OSError, tarfile.TarError) as err:
        raise ReleaseError(f"buildroot-hash: cannot read {archive}: {err}") from None
    return "\n".join(lines) + "\n"


def cmd_buildroot_hash(args: argparse.Namespace) -> None:
    sys.stdout.write(buildroot_hash(Path(args.archive)))


# ---------------------------------------------------------------- main


def parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="command", required=True)

    v = sub.add_parser("version", help="print the workspace version and check a tag")
    v.add_argument("--manifest", default=str(REPO_ROOT / "Cargo.toml"))
    v.add_argument("--tag", help="release tag to check against the version")
    v.add_argument("--require-on-main", metavar="REF", help="fail unless the tag's commit is on REF")
    v.set_defaults(func=cmd_version)

    a = sub.add_parser("asset-name", help="print the archive name")
    a.add_argument("--version", required=True)
    a.add_argument("--target")
    a.add_argument("--dev", action="store_true",
                   help="the developer archive (C library), Linux targets only")
    a.add_argument("--mobile", metavar="PLATFORM",
                   help="the mobile C library: " + " or ".join(MOBILE_PLATFORMS))
    a.set_defaults(func=cmd_asset_name)

    e = sub.add_parser("assets", help="print every archive name a release publishes")
    e.add_argument("--version", required=True)
    e.set_defaults(func=cmd_assets)

    k = sub.add_parser("package", help="build one release archive")
    k.add_argument("--version", required=True)
    k.add_argument("--target", required=True)
    k.add_argument("--bin-dir", required=True, help="directory holding coppa and coppad")
    k.add_argument("--notices", required=True, help="third-party licence file")
    k.add_argument("--out", required=True, help="directory to write the archive into")
    k.add_argument("--repo-root", default=str(REPO_ROOT), help=argparse.SUPPRESS)
    k.set_defaults(func=cmd_package)

    x = sub.add_parser("package-dev", help="build one developer archive (C library)")
    x.add_argument("--version", required=True)
    x.add_argument("--target", required=True)
    x.add_argument("--stage", required=True,
                   help="prefix staged by tools/ffi/install.sh --relocatable")
    x.add_argument("--notices", required=True, help="third-party licence file")
    x.add_argument("--out", required=True, help="directory to write the archive into")
    x.add_argument("--repo-root", default=str(REPO_ROOT), help=argparse.SUPPRESS)
    x.set_defaults(func=cmd_package_dev)

    m = sub.add_parser("package-android", help="build the Android AAR (COP-171)")
    m.add_argument("--version", required=True)
    m.add_argument("--jni", required=True,
                   help="stage written by tools/ffi/package-android.sh (<abi>/libcoppa_ffi.so)")
    m.add_argument("--notices", required=True, help="third-party licence file")
    m.add_argument("--out", required=True, help="directory to write the AAR into")
    m.add_argument("--repo-root", default=str(REPO_ROOT), help=argparse.SUPPRESS)
    m.set_defaults(func=cmd_package_android)

    i = sub.add_parser("package-ios", help="zip the iOS XCFramework (COP-171)")
    i.add_argument("--version", required=True)
    i.add_argument("--xcframework", required=True,
                   help="CoppaFFI.xcframework assembled by tools/ffi/package-ios.sh")
    i.add_argument("--notices", required=True, help="third-party licence file")
    i.add_argument("--out", required=True, help="directory to write the zip into")
    i.add_argument("--repo-root", default=str(REPO_ROOT), help=argparse.SUPPRESS)
    i.set_defaults(func=cmd_package_ios)

    d = sub.add_parser("deb", help="build a Debian package candidate")
    d.add_argument("--version", required=True)
    d.add_argument("--target", required=True)
    d.add_argument("--bin-dir", required=True)
    d.add_argument("--notices", required=True)
    d.add_argument("--out", required=True)
    d.add_argument("--repo-root", default=str(REPO_ROOT), help=argparse.SUPPRESS)
    d.set_defaults(func=cmd_deb)

    s = sub.add_parser("sums", help="write SHA256SUMS for the archives in DIR")
    s.add_argument("dir")
    s.set_defaults(func=cmd_sums)

    n = sub.add_parser("notes", help="render the release notes")
    n.add_argument("--version", required=True)
    n.add_argument("--first", action="store_true", help="first release: link the full history")
    n.add_argument("--template", default=str(NOTES_TEMPLATE), help=argparse.SUPPRESS)
    n.set_defaults(func=cmd_notes)

    b = sub.add_parser("buildroot-hash",
                       help="print the X6100 Buildroot package's coppa.hash for a release archive")
    b.add_argument("--archive", required=True,
                   help="the published armv7-unknown-linux-gnueabihf release archive")
    b.set_defaults(func=cmd_buildroot_hash)
    return p


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    try:
        args.func(args)
    except ReleaseError as err:
        print(f"error: {err}", file=sys.stderr)
        return err.code
    return 0


if __name__ == "__main__":
    sys.exit(main())
