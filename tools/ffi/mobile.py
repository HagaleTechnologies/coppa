#!/usr/bin/env python3
"""Checks for coppa's mobile C libraries (COP-171).

Used by tools/ffi/package-ios.sh and tools/ffi/package-android.sh, which the
release workflow runs, and tested by tools/ffi/test_mobile.py. Python 3.11+,
standard library only.

Subcommands:
  check-apple-lib    an iOS or iOS-simulator static library (ar of Mach-O objects)
  check-android-lib  an Android shared library (ELF64)
  check-xcframework  the assembled CoppaFFI.xcframework directory

A passing check prints one summary line and exits 0. A failing check prints
`error: <what and where>` and exits 1. Bad usage exits 64.
"""

from __future__ import annotations

import argparse
import plistlib
import re
import struct
import sys
from pathlib import Path
from typing import NoReturn

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_HEADER = REPO_ROOT / "crates" / "coppa-ffi" / "coppa.h"

MODULE_NAME = "CoppaFFI"
LIBRARY_NAME = "libcoppa_ffi.a"
MODULE_MAP = f'module {MODULE_NAME} {{\n    header "coppa.h"\n    export *\n}}\n'

# Mach-O constants (mach-o/loader.h, mach/machine.h).
MH_MAGIC_64 = 0xFEEDFACF
CPU_TYPE_ARM64 = 0x0100000C
LC_SYMTAB = 0x2
LC_VERSION_MIN_IPHONEOS = 0x25
LC_BUILD_VERSION = 0x32
PLATFORM_IOS = 2
PLATFORM_IOSSIMULATOR = 7
N_STAB = 0xE0
N_TYPE = 0x0E
N_EXT = 0x01
N_SECT = 0x0E

APPLE_PLATFORMS = ("ios", "ios-simulator")

# ELF constants (elf.h).
ELF_MACHINE = {"arm64-v8a": 183, "x86_64": 62}
ELF_MACHINE_NAME = {183: "AArch64", 62: "x86-64"}
ANDROID_ABIS = tuple(ELF_MACHINE)
ET_DYN = 3
PT_LOAD = 1
SHT_DYNAMIC = 6
SHT_DYNSYM = 11
DT_NULL = 0
DT_NEEDED = 1
DT_SONAME = 14
STB_GLOBAL = 1
STT_FUNC = 2
SONAME = "libcoppa_ffi.so"
MIN_LOAD_ALIGN = 16384
ALLOWED_NEEDED = ("libc.so", "libdl.so", "liblog.so", "libm.so")

# The archive symbol tables: BSD (__.SYMDEF*), GNU (/ and /SYM64/), and the
# GNU long-name table (//).
AR_SKIP = re.compile(r"^(__\.SYMDEF.*|/|//|/SYM64/?)$")

DECL_RE = re.compile(r"coppa_[a-z0-9_]*\(")


class CheckError(Exception):
    """A check failed. `code` is the process exit status."""

    def __init__(self, message: str, code: int = 1) -> None:
        super().__init__(message)
        self.code = code


# ---------------------------------------------------------------- coppa.h


def declared_functions(header: Path) -> list[str]:
    """Every function coppa.h declares, sorted.

    The same rule as the awk extractor in tools/release/smoke-linux.sh: a
    declaration starts on a COPPA_API line, and a deprecated one carries the
    name on a later line.
    """
    try:
        lines = header.read_text(encoding="utf-8").splitlines()
    except FileNotFoundError:
        raise CheckError(f"{header} is missing") from None
    names: set[str] = set()
    i = 0
    while i < len(lines):
        if lines[i].startswith("COPPA_API"):
            text = lines[i]
            while not DECL_RE.search(text) and i + 1 < len(lines):
                i += 1
                text += " " + lines[i]
            found = DECL_RE.search(text)
            if found:
                names.add(found.group(0)[:-1])
        i += 1
    if not names:
        raise CheckError(f"{header} declares no coppa_* functions")
    return sorted(names)


def compare_exports(where: str, declared: list[str], exported: set[str]) -> None:
    missing = sorted(set(declared) - exported)
    extra = sorted(exported - set(declared))
    problems = []
    if missing:
        problems.append("missing " + ", ".join(missing))
    if extra:
        problems.append("not declared in coppa.h: " + ", ".join(extra))
    if problems:
        raise CheckError(f"{where}: exports do not match coppa.h: " + "; ".join(problems))


# ---------------------------------------------------------------- ar and Mach-O


def ar_members(data: bytes, where: str) -> list[tuple[str, bytes]]:
    """(name, bytes) for every member of a System V or BSD ar archive."""
    if not data.startswith(b"!<arch>\n"):
        raise CheckError(f"{where} is not an ar archive")
    members: list[tuple[str, bytes]] = []
    long_names = b""
    pos = 8
    while pos < len(data):
        if pos + 60 > len(data):
            raise CheckError(f"{where}: truncated member header at offset {pos}")
        header = data[pos:pos + 60]
        if header[58:60] != b"`\n":
            raise CheckError(f"{where}: bad member header at offset {pos}")
        raw_name = header[0:16].decode("ascii", "replace").rstrip(" ")
        try:
            size = int(header[48:58].decode("ascii").strip())
        except ValueError:
            raise CheckError(f"{where}: bad member size at offset {pos}") from None
        body = data[pos + 60:pos + 60 + size]
        if len(body) != size:
            raise CheckError(f"{where}: truncated member at offset {pos}")
        if raw_name.startswith("#1/"):
            name_len = int(raw_name[3:])
            name = body[:name_len].rstrip(b"\0").decode("utf-8", "replace")
            body = body[name_len:]
        elif raw_name == "//":
            long_names = body
            name = raw_name
        elif raw_name.startswith("/") and raw_name[1:].isdigit():
            start = int(raw_name[1:])
            end = long_names.find(b"/\n", start)
            name = long_names[start:end if end >= 0 else len(long_names)].decode("utf-8", "replace")
        else:
            name = raw_name[:-1] if raw_name.endswith("/") and raw_name not in ("/", "//") else raw_name
        members.append((name, body))
        pos += 60 + size + (size & 1)
    return members


def version_text(packed: int) -> str:
    """A Mach-O X.Y.Z version (xxxx.yy.zz nibbles) as text, without a zero patch."""
    major, minor, patch = packed >> 16, (packed >> 8) & 0xFF, packed & 0xFF
    return f"{major}.{minor}.{patch}" if patch else f"{major}.{minor}"


def parse_version(text: str) -> int:
    parts = text.split(".")
    if not 1 <= len(parts) <= 3 or not all(p.isdigit() for p in parts):
        raise CheckError(f"version {text!r} is not X.Y or X.Y.Z", 64)
    nums = [int(p) for p in parts] + [0] * (3 - len(parts))
    return (nums[0] << 16) | (nums[1] << 8) | nums[2]


def macho_object(data: bytes, where: str) -> tuple[int, list[tuple[int, int]], set[str]]:
    """(cputype, [(platform, minos)], defined external symbols) of a 64-bit Mach-O object.

    LC_VERSION_MIN_IPHONEOS is reported as platform PLATFORM_IOS.
    """
    if len(data) < 32:
        raise CheckError(f"{where}: too short for a Mach-O header")
    magic, cputype, _sub, _filetype, ncmds, _sizeofcmds, _flags, _res = struct.unpack_from(
        "<8I", data, 0
    )
    if magic != MH_MAGIC_64:
        raise CheckError(f"{where}: not a 64-bit little-endian Mach-O object")
    platforms: list[tuple[int, int]] = []
    symbols: set[str] = set()
    off = 32
    for _ in range(ncmds):
        if off + 8 > len(data):
            raise CheckError(f"{where}: truncated load command")
        cmd, cmdsize = struct.unpack_from("<2I", data, off)
        if cmdsize < 8 or off + cmdsize > len(data):
            raise CheckError(f"{where}: bad load command size {cmdsize}")
        if cmd == LC_BUILD_VERSION:
            platform, minos = struct.unpack_from("<2I", data, off + 8)
            platforms.append((platform, minos))
        elif cmd == LC_VERSION_MIN_IPHONEOS:
            (version,) = struct.unpack_from("<I", data, off + 8)
            platforms.append((PLATFORM_IOS, version))
        elif cmd == LC_SYMTAB:
            symoff, nsyms, stroff, strsize = struct.unpack_from("<4I", data, off + 8)
            if symoff + nsyms * 16 > len(data) or stroff + strsize > len(data):
                raise CheckError(f"{where}: symbol table outside the object")
            strtab = data[stroff:stroff + strsize]
            for i in range(nsyms):
                n_strx, n_type, _sect, _desc, _value = struct.unpack_from(
                    "<IBBHQ", data, symoff + i * 16
                )
                if n_type & N_STAB or not n_type & N_EXT or (n_type & N_TYPE) != N_SECT:
                    continue
                end = strtab.find(b"\0", n_strx)
                symbols.add(strtab[n_strx:end if end >= 0 else len(strtab)].decode("utf-8", "replace"))
        off += cmdsize
    return cputype, platforms, symbols


def check_apple_lib(path: Path, platform: str, min_os: str, header: Path) -> str:
    """Check an iOS or iOS-simulator static library; return the summary line."""
    if platform not in APPLE_PLATFORMS:
        raise CheckError(f"platform {platform!r}: expected one of {', '.join(APPLE_PLATFORMS)}", 64)
    want_platform = PLATFORM_IOS if platform == "ios" else PLATFORM_IOSSIMULATOR
    limit = parse_version(min_os)
    declared = declared_functions(header)
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        raise CheckError(f"{path} is missing") from None
    objects = 0
    exported: set[str] = set()
    highest = 0
    for name, body in ar_members(data, str(path)):
        if AR_SKIP.match(name):
            continue
        where = f"{path}({name})"
        cputype, platforms, symbols = macho_object(body, where)
        objects += 1
        if cputype != CPU_TYPE_ARM64:
            raise CheckError(f"{where}: CPU type {cputype:#x}, expected arm64 ({CPU_TYPE_ARM64:#x})")
        if not platforms:
            raise CheckError(f"{where}: no LC_BUILD_VERSION or LC_VERSION_MIN_IPHONEOS")
        for got, minos in platforms:
            if got != want_platform:
                raise CheckError(
                    f"{where}: platform {got}, expected {want_platform} ({platform})"
                )
            if minos > limit:
                raise CheckError(
                    f"{where}: minimum OS {version_text(minos)} is newer than {min_os}"
                )
            highest = max(highest, minos)
        exported |= {s[1:] for s in symbols if s.startswith("_coppa_")}
    if objects == 0:
        raise CheckError(f"{path}: no Mach-O objects")
    compare_exports(str(path), declared, exported)
    return (
        f"checked {path}: {objects} arm64 objects, platform {platform}, "
        f"minimum OS {version_text(highest)}, {len(declared)} exports match coppa.h"
    )


# ---------------------------------------------------------------- ELF


def c_string(table: bytes, offset: int) -> str:
    end = table.find(b"\0", offset)
    return table[offset:end if end >= 0 else len(table)].decode("utf-8", "replace")


def check_android_lib(path: Path, abi: str, header: Path) -> str:
    """Check an Android shared library; return the summary line."""
    if abi not in ELF_MACHINE:
        raise CheckError(f"ABI {abi!r}: expected one of {', '.join(ANDROID_ABIS)}", 64)
    declared = declared_functions(header)
    try:
        data = path.read_bytes()
    except FileNotFoundError:
        raise CheckError(f"{path} is missing") from None
    if len(data) < 64 or data[:4] != b"\x7fELF":
        raise CheckError(f"{path} is not an ELF file")
    if data[4] != 2 or data[5] != 1:
        raise CheckError(f"{path} is not a 64-bit little-endian ELF file")
    e_type, e_machine = struct.unpack_from("<HH", data, 16)
    if e_type != ET_DYN:
        raise CheckError(f"{path}: ELF type {e_type}, expected a shared object ({ET_DYN})")
    if e_machine != ELF_MACHINE[abi]:
        raise CheckError(
            f"{path}: machine {e_machine}, expected {ELF_MACHINE[abi]} for {abi}"
        )
    e_phoff, e_shoff = struct.unpack_from("<QQ", data, 32)
    e_phentsize, e_phnum, e_shentsize, e_shnum = struct.unpack_from("<HHHH", data, 54)

    aligns = []
    for i in range(e_phnum):
        base = e_phoff + i * e_phentsize
        if base + 56 > len(data):
            raise CheckError(f"{path}: program header outside the file")
        p_type = struct.unpack_from("<I", data, base)[0]
        if p_type == PT_LOAD:
            aligns.append(struct.unpack_from("<Q", data, base + 48)[0])
    if not aligns:
        raise CheckError(f"{path}: no PT_LOAD segment")
    if min(aligns) < MIN_LOAD_ALIGN:
        raise CheckError(
            f"{path}: PT_LOAD alignment {min(aligns)}, expected at least {MIN_LOAD_ALIGN} "
            "(link with -Wl,-z,max-page-size=16384)"
        )

    sections = []
    for i in range(e_shnum):
        base = e_shoff + i * e_shentsize
        if base + 64 > len(data):
            raise CheckError(f"{path}: section header outside the file")
        _name, sh_type, _flags, _addr, sh_offset, sh_size, sh_link = struct.unpack_from(
            "<IIQQQQI", data, base
        )
        sections.append((sh_type, sh_offset, sh_size, sh_link))

    def section_bytes(index: int) -> bytes:
        if index >= len(sections):
            raise CheckError(f"{path}: section index {index} out of range")
        _t, offset, size, _l = sections[index]
        if offset + size > len(data):
            raise CheckError(f"{path}: section {index} outside the file")
        return data[offset:offset + size]

    needed: list[str] = []
    sonames: list[str] = []
    dynamic = [s for s in sections if s[0] == SHT_DYNAMIC]
    if not dynamic:
        raise CheckError(f"{path}: no dynamic section")
    _t, offset, size, link = dynamic[0]
    strtab = section_bytes(link)
    for pos in range(offset, offset + size - 15, 16):
        tag, value = struct.unpack_from("<qQ", data, pos)
        if tag == DT_NULL:
            break
        if tag == DT_NEEDED:
            needed.append(c_string(strtab, value))
        elif tag == DT_SONAME:
            sonames.append(c_string(strtab, value))
    if sonames != [SONAME]:
        got = sonames[0] if sonames else "none"
        raise CheckError(f"{path}: SONAME {got}, expected {SONAME}")
    unexpected = sorted(set(needed) - set(ALLOWED_NEEDED))
    if unexpected:
        raise CheckError(
            f"{path}: NEEDED {', '.join(unexpected)} not in {', '.join(ALLOWED_NEEDED)}"
        )

    exported: set[str] = set()
    for sh_type, offset, size, link in sections:
        if sh_type != SHT_DYNSYM:
            continue
        names = section_bytes(link)
        for pos in range(offset, offset + size - 23, 24):
            st_name, st_info, _other, st_shndx = struct.unpack_from("<IBBH", data, pos)
            if st_shndx == 0 or st_info >> 4 != STB_GLOBAL or st_info & 0xF != STT_FUNC:
                continue
            name = c_string(names, st_name)
            if name.startswith("coppa_"):
                exported.add(name)
    compare_exports(str(path), declared, exported)
    return (
        f"checked {abi}/{path.name}: {ELF_MACHINE_NAME[e_machine]}, SONAME {SONAME}, "
        f"LOAD alignment {min(aligns)}, NEEDED {' '.join(sorted(needed)) or 'nothing'}, "
        f"{len(declared)} exports match coppa.h"
    )


# ---------------------------------------------------------------- XCFramework

SLICES = {
    "ios-arm64": ("ios", None),
    "ios-arm64-simulator": ("ios-simulator", "simulator"),
}


def check_xcframework(directory: Path, header: Path, min_os: str = "15.0") -> str:
    """Check an assembled CoppaFFI.xcframework; return the summary line."""
    plist_path = directory / "Info.plist"
    try:
        info = plistlib.loads(plist_path.read_bytes())
    except FileNotFoundError:
        raise CheckError(f"{plist_path} is missing") from None
    except plistlib.InvalidFileException as err:
        raise CheckError(f"{plist_path}: {err}") from None
    libraries = info.get("AvailableLibraries") if isinstance(info, dict) else None
    if not isinstance(libraries, list):
        raise CheckError(f"{plist_path} has no AvailableLibraries list")
    by_id = {}
    for lib in libraries:
        if not isinstance(lib, dict):
            raise CheckError(f"{plist_path}: AvailableLibraries holds a non-dictionary")
        by_id[lib.get("LibraryIdentifier")] = lib
    if len(libraries) != len(SLICES) or set(by_id) != set(SLICES):
        raise CheckError(
            f"{plist_path} lists {sorted(str(k) for k in by_id)}, expected {sorted(SLICES)}"
        )
    want_header = header.read_bytes()
    entries = sorted(p.name for p in directory.iterdir())
    if entries != sorted(["Info.plist", *SLICES]):
        raise CheckError(f"{directory} holds {entries}, expected Info.plist and {sorted(SLICES)}")
    for ident, (platform, variant) in SLICES.items():
        lib = by_id[ident]
        where = f"{plist_path} ({ident})"
        expect = {
            "LibraryPath": LIBRARY_NAME,
            "HeadersPath": "Headers",
            "SupportedPlatform": "ios",
            "SupportedArchitectures": ["arm64"],
        }
        for key, value in expect.items():
            if lib.get(key) != value:
                raise CheckError(f"{where}: {key} is {lib.get(key)!r}, expected {value!r}")
        if lib.get("SupportedPlatformVariant") != variant:
            raise CheckError(
                f"{where}: SupportedPlatformVariant is {lib.get('SupportedPlatformVariant')!r}, "
                f"expected {variant!r}"
            )
        slice_dir = directory / ident
        headers = slice_dir / "Headers" / MODULE_NAME
        got_header = headers / "coppa.h"
        if not got_header.is_file() or got_header.read_bytes() != want_header:
            raise CheckError(f"{got_header} is missing or differs from {header}")
        modulemap = headers / "module.modulemap"
        if not modulemap.is_file() or modulemap.read_text(encoding="utf-8") != MODULE_MAP:
            raise CheckError(f"{modulemap} is missing or differs from the expected module map")
        check_apple_lib(slice_dir / LIBRARY_NAME, platform, min_os, header)
    return f"checked {directory}: {', '.join(SLICES)}, coppa.h and module map in both slices"


# ---------------------------------------------------------------- main


class Parser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:
        self.print_usage(sys.stderr)
        print(f"error: {message}", file=sys.stderr)
        sys.exit(64)


def parser() -> argparse.ArgumentParser:
    p = Parser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="command", required=True, parser_class=Parser)

    a = sub.add_parser("check-apple-lib", help="check an iOS static library")
    a.add_argument("--platform", required=True, choices=APPLE_PLATFORMS)
    a.add_argument("--min-os", required=True)
    a.add_argument("--header", default=str(DEFAULT_HEADER))
    a.add_argument("lib")
    a.set_defaults(func=lambda ns: check_apple_lib(
        Path(ns.lib), ns.platform, ns.min_os, Path(ns.header)))

    d = sub.add_parser("check-android-lib", help="check an Android shared library")
    d.add_argument("--abi", required=True, choices=ANDROID_ABIS)
    d.add_argument("--header", default=str(DEFAULT_HEADER))
    d.add_argument("lib")
    d.set_defaults(func=lambda ns: check_android_lib(Path(ns.lib), ns.abi, Path(ns.header)))

    x = sub.add_parser("check-xcframework", help="check an assembled CoppaFFI.xcframework")
    x.add_argument("--header", default=str(DEFAULT_HEADER))
    x.add_argument("dir")
    x.set_defaults(func=lambda ns: check_xcframework(Path(ns.dir), Path(ns.header)))
    return p


def main(argv: list[str] | None = None) -> int:
    args = parser().parse_args(argv)
    try:
        print(args.func(args))
    except CheckError as err:
        print(f"error: {err}", file=sys.stderr)
        return err.code
    return 0


if __name__ == "__main__":
    sys.exit(main())
