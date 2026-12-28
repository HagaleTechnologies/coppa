"""Tests for tools/ffi/install.sh and coppa.pc (COP-277).

Run: python3 -m unittest discover -s tools/ffi -v

`Layout` and `Docs` always run (Layout needs Linux with cc, ar, readelf and
pkg-config). `Layout` installs a small fake library with `--lib-dir`, so it
needs no cargo build. `EndToEnd` runs a real release build of coppa-ffi
(about a minute from cold) and only runs with COPPA_FFI_E2E=1; ci.yml's
check job sets it.
"""

from __future__ import annotations

import os
import platform
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
INSTALL = HERE / "install.sh"
TEMPLATE = HERE / "coppa.pc.in"
HEADER = REPO_ROOT / "crates" / "coppa-ffi" / "coppa.h"
LINK_LOOPBACK = REPO_ROOT / "crates" / "coppa-ffi" / "examples" / "c" / "link_loopback.c"
INSTALLED_VERSION = HERE / "installed_version.c"

sys.path.insert(0, str(REPO_ROOT / "tools" / "release"))
import release  # noqa: E402

# Variables that could point a compiler, linker, loader or pkg-config at
# anything other than the prefix under test.
SEARCH_VARS = (
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "LIBRARY_PATH",
    "LD_LIBRARY_PATH",
    "PKG_CONFIG_PATH",
    "PKG_CONFIG_LIBDIR",
    "PKG_CONFIG_SYSROOT_DIR",
    "PKG_CONFIG_ALLOW_SYSTEM_CFLAGS",
    "PKG_CONFIG_ALLOW_SYSTEM_LIBS",
    "DESTDIR",
)
TOOLS = ("cc", "ar", "readelf", "pkg-config")


def header_abi(path: Path = HEADER) -> tuple[int, int]:
    text = path.read_text(encoding="utf-8")
    major = re.search(r"^#define COPPA_ABI_VERSION_MAJOR ([0-9]+)$", text, re.M)
    minor = re.search(r"^#define COPPA_ABI_VERSION_MINOR ([0-9]+)$", text, re.M)
    assert major and minor, f"{path} lacks the ABI defines"
    return int(major.group(1)), int(minor.group(1))


def clean_env(**extra: str) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in SEARCH_VARS}
    env.update(extra)
    return env


def run(cmd: list[str], **kwargs) -> subprocess.CompletedProcess[str]:
    kwargs.setdefault("capture_output", True)
    kwargs.setdefault("text", True)
    kwargs.setdefault("check", False)
    return subprocess.run(cmd, **kwargs)


def install(*args: str, script: Path = INSTALL, destdir: str | None = None):
    env = clean_env()
    if destdir is not None:
        env["DESTDIR"] = destdir
    return run([str(script), *args], env=env)


def pkg_config(prefix: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = clean_env(PKG_CONFIG_LIBDIR=str(prefix / "lib" / "pkgconfig"), PKG_CONFIG_PATH="")
    return run(["pkg-config", *args], env=env)


def soname_of(lib: Path) -> str:
    out = run(["readelf", "-d", str(lib)], check=True).stdout
    m = re.search(r"\(SONAME\).*\[(.*)\]", out)
    return m.group(1) if m else ""


def needed_of(binary: Path) -> list[str]:
    out = run(["readelf", "-d", str(binary)], check=True).stdout
    return re.findall(r"\(NEEDED\).*\[(.*)\]", out)


def make_fake_lib(directory: Path, soname: str | None, with_archive: bool = True) -> Path:
    """libcoppa_ffi.so (with `soname`, or none) and libcoppa_ffi.a in `directory`."""
    directory.mkdir(parents=True, exist_ok=True)
    src = directory / "fake.c"
    src.write_text('const char *coppa_version(void) { return "fake"; }\n', encoding="utf-8")
    cmd = ["cc", "-shared", "-fPIC", "-o", str(directory / "libcoppa_ffi.so"), str(src)]
    if soname:
        cmd[1:1] = [f"-Wl,-soname,{soname}"]
    run(cmd, check=True)
    if with_archive:
        run(["cc", "-c", "-fPIC", "-o", str(directory / "fake.o"), str(src)], check=True)
        run(["ar", "rcs", str(directory / "libcoppa_ffi.a"), str(directory / "fake.o")], check=True)
    return directory


def tree(root: Path) -> dict[str, tuple]:
    """Every path below root: (kind, mode, link target or file bytes)."""
    out: dict[str, tuple] = {}
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root).as_posix()
        st = path.lstat()
        if stat.S_ISLNK(st.st_mode):
            out[rel] = ("link", os.readlink(path))
        elif stat.S_ISDIR(st.st_mode):
            out[rel] = ("dir", stat.S_IMODE(st.st_mode))
        else:
            out[rel] = ("file", stat.S_IMODE(st.st_mode), path.read_bytes())
    return out


def files_below(root: Path) -> list[str]:
    return sorted(
        p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_symlink() or not p.is_dir()
    )


def pc_fields(pc: Path) -> dict[str, str]:
    fields: dict[str, str] = {}
    for line in pc.read_text(encoding="utf-8").splitlines():
        m = re.match(r"^([A-Za-z.]+)(=|: )(.*)$", line)
        if m:
            fields[m.group(1)] = m.group(3)
    return fields


def expected_files(major: int, minor: int) -> list[str]:
    return sorted(
        [
            "include/coppa/coppa.h",
            "lib/libcoppa_ffi.a",
            "lib/libcoppa_ffi.so",
            f"lib/libcoppa_ffi.so.{major}",
            f"lib/libcoppa_ffi.so.{major}.{minor}",
            "lib/pkgconfig/coppa.pc",
        ]
    )


def have_tools() -> bool:
    return platform.system() == "Linux" and all(shutil.which(t) for t in TOOLS)


@unittest.skipUnless(have_tools(), "needs Linux with cc, ar, readelf and pkg-config")
class Layout(unittest.TestCase):
    """install.sh --lib-dir with a fake library: layout, coppa.pc, errors."""

    STATIC = "-lm -lc"

    @classmethod
    def setUpClass(cls) -> None:
        cls._tmp = tempfile.TemporaryDirectory(prefix="coppa-ffi-layout-")
        cls.tmp = Path(cls._tmp.name)
        cls.major, cls.minor = header_abi()
        cls.libs = make_fake_lib(cls.tmp / "fake", f"libcoppa_ffi.so.{cls.major}")
        cls.version = release.read_version(REPO_ROOT / "Cargo.toml")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._tmp.cleanup()

    def scratch(self) -> Path:
        d = Path(tempfile.mkdtemp(prefix="case-", dir=self.tmp))
        return d

    def lib_args(self, libs: Path | None = None) -> list[str]:
        return ["--lib-dir", str(libs or self.libs), "--static-libs", self.STATIC]

    def test_destdir_layout_links_and_modes(self) -> None:
        stage = self.scratch() / "stage"
        r = install("--prefix", "/opt/coppa", *self.lib_args(), destdir=str(stage))
        self.assertEqual(r.returncode, 0, r.stderr)
        root = stage / "opt" / "coppa"
        self.assertEqual(files_below(stage), [f"opt/coppa/{f}" for f in expected_files(self.major, self.minor)])
        real = f"libcoppa_ffi.so.{self.major}.{self.minor}"
        self.assertEqual(os.readlink(root / "lib" / f"libcoppa_ffi.so.{self.major}"), real)
        self.assertEqual(os.readlink(root / "lib" / "libcoppa_ffi.so"), f"libcoppa_ffi.so.{self.major}")
        self.assertFalse((root / "lib" / real).is_symlink())
        modes = {
            rel: stat.S_IMODE((root / rel).lstat().st_mode)
            for rel in expected_files(self.major, self.minor)
            if not (root / rel).is_symlink()
        }
        self.assertEqual(
            modes,
            {
                "include/coppa/coppa.h": 0o644,
                "lib/libcoppa_ffi.a": 0o644,
                f"lib/{real}": 0o755,
                "lib/pkgconfig/coppa.pc": 0o644,
            },
        )
        self.assertEqual((root / "include/coppa/coppa.h").read_bytes(), HEADER.read_bytes())
        self.assertEqual((root / "lib" / real).read_bytes(), (self.libs / "libcoppa_ffi.so").read_bytes())
        pc = (root / "lib/pkgconfig/coppa.pc").read_text(encoding="utf-8")
        self.assertEqual(pc.splitlines()[0], "prefix=/opt/coppa")
        self.assertNotIn(str(stage), pc)
        self.assertEqual(
            r.stdout.splitlines(),
            [
                f"installed coppa {self.version} (C ABI {self.major}.{self.minor}) into "
                f"{stage}/opt/coppa (coppa.pc says prefix=/opt/coppa)",
                "  include/coppa/coppa.h",
                f"  lib/{real}",
                f"  lib/libcoppa_ffi.so.{self.major} -> {real}",
                f"  lib/libcoppa_ffi.so -> libcoppa_ffi.so.{self.major}",
                "  lib/libcoppa_ffi.a",
                "  lib/pkgconfig/coppa.pc",
                "to use it: export PKG_CONFIG_PATH=/opt/coppa/lib/pkgconfig",
                "           export LD_LIBRARY_PATH=/opt/coppa/lib (or run ldconfig for a system prefix)",
            ],
        )

    def test_abi_and_version_come_from_header_and_manifest(self) -> None:
        fake_repo = self.scratch() / "repo"
        (fake_repo / "tools" / "ffi").mkdir(parents=True)
        shutil.copy2(INSTALL, fake_repo / "tools" / "ffi" / "install.sh")
        shutil.copy2(TEMPLATE, fake_repo / "tools" / "ffi" / "coppa.pc.in")
        (fake_repo / "crates" / "coppa-ffi").mkdir(parents=True)
        (fake_repo / "crates" / "coppa-ffi" / "coppa.h").write_text(
            "#define COPPA_ABI_VERSION_MAJOR 7\n#define COPPA_ABI_VERSION_MINOR 3\n", encoding="utf-8"
        )
        (fake_repo / "Cargo.toml").write_text(
            '[package]\nname = "x"\nversion = "1.0.0"\n\n'
            '[workspace.package]\nversion = "9.9.9"\nedition = "2021"\n',
            encoding="utf-8",
        )
        libs = make_fake_lib(self.scratch() / "fake7", "libcoppa_ffi.so.7")
        prefix = self.scratch() / "prefix"
        r = install(
            "--prefix", str(prefix), *self.lib_args(libs), script=fake_repo / "tools" / "ffi" / "install.sh"
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(files_below(prefix), expected_files(7, 3))
        self.assertEqual(os.readlink(prefix / "lib" / "libcoppa_ffi.so.7"), "libcoppa_ffi.so.7.3")
        fields = pc_fields(prefix / "lib/pkgconfig/coppa.pc")
        self.assertEqual(fields["Version"], "9.9.9")
        self.assertIn("C ABI 7.3", fields["Description"])
        self.assertIn("installed coppa 9.9.9 (C ABI 7.3)", r.stdout)

    def test_usage_errors(self) -> None:
        stage = self.scratch() / "stage"
        cases = {
            "relative prefix": ["--prefix", "relative/dir", *self.lib_args()],
            "prefix with a space": ["--prefix", "/opt/my coppa", *self.lib_args()],
            "--lib-dir alone": ["--prefix", "/opt/coppa", "--lib-dir", str(self.libs)],
            "--static-libs alone": ["--prefix", "/opt/coppa", "--static-libs", self.STATIC],
            "in-tree target dir": ["--prefix", "/opt/coppa", "--target-dir", str(REPO_ROOT / "target")],
            "unknown option": ["--prefix", "/opt/coppa", "--libdir", "/x", *self.lib_args()],
        }
        for name, args in cases.items():
            with self.subTest(name):
                r = install(*args, destdir=str(stage))
                self.assertEqual(r.returncode, 64, r.stderr)
                self.assertIn("usage:", r.stderr)
                self.assertTrue(r.stderr.startswith("error: "), r.stderr)
                self.assertFalse(stage.exists(), f"{name} installed something")

    def test_soname_mismatch_installs_nothing(self) -> None:
        expected = f"libcoppa_ffi.so.{self.major}"
        wrong = f"libcoppa_ffi.so.{self.major + 1}"
        for soname in (wrong, None):
            with self.subTest(soname=soname):
                libs = make_fake_lib(self.scratch() / "bad", soname)
                prefix = self.scratch() / "prefix"
                r = install("--prefix", str(prefix), *self.lib_args(libs))
                self.assertEqual(r.returncode, 1, r.stderr)
                self.assertIn(f"has SONAME '{soname or ''}'", r.stderr)
                self.assertIn(expected, r.stderr)
                self.assertFalse(prefix.exists(), "a SONAME mismatch installed something")

    def test_missing_input_installs_nothing(self) -> None:
        libs = make_fake_lib(self.scratch() / "noarchive", f"libcoppa_ffi.so.{self.major}", with_archive=False)
        prefix = self.scratch() / "prefix"
        r = install("--prefix", str(prefix), *self.lib_args(libs))
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn(f"missing input: {libs / 'libcoppa_ffi.a'}", r.stderr)
        self.assertFalse(prefix.exists())

    def test_reinstall_is_idempotent(self) -> None:
        prefix = self.scratch() / "prefix"
        first = install("--prefix", str(prefix), *self.lib_args())
        self.assertEqual(first.returncode, 0, first.stderr)
        before = tree(prefix)
        second = install("--prefix", str(prefix), *self.lib_args())
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(tree(prefix), before)
        self.assertEqual(second.stdout, first.stdout)

    def test_pc_validates_and_resolves(self) -> None:
        prefix = self.scratch() / "prefix"
        r = install("--prefix", str(prefix), *self.lib_args())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.splitlines()[0].split(" into ")[1], str(prefix))
        v = pkg_config(prefix, "--validate", "coppa")
        self.assertEqual(v.returncode, 0, v.stdout + v.stderr)
        self.assertEqual(pkg_config(prefix, "--modversion", "coppa").stdout.strip(), self.version)
        self.assertEqual(
            pkg_config(prefix, "--cflags", "--libs", "coppa").stdout.strip(),
            f"-I{prefix}/include -I{prefix}/include/coppa -L{prefix}/lib -lcoppa_ffi",
        )
        self.assertEqual(
            pkg_config(prefix, "--static", "--libs", "coppa").stdout.strip(),
            f"-L{prefix}/lib -lcoppa_ffi {self.STATIC}",
        )
        fields = pc_fields(prefix / "lib/pkgconfig/coppa.pc")
        self.assertEqual(fields["Libs.private"], self.STATIC)
        self.assertEqual(fields["Description"], f"Coppa OFDM modem C library, C ABI {self.major}.{self.minor}")

    def test_relocatable_pc_follows_the_directory(self) -> None:
        base = self.scratch()
        first = base / "first"
        r = install("--prefix", str(first), "--relocatable", *self.lib_args())
        self.assertEqual(r.returncode, 0, r.stderr)
        pc = (first / "lib/pkgconfig/coppa.pc").read_text(encoding="utf-8")
        self.assertEqual(pc.splitlines()[0], "prefix=${pcfiledir}/../..")
        self.assertNotIn(str(first), pc)
        moved = base / "moved"
        first.rename(moved)
        rel = f"{moved}/lib/pkgconfig/../.."
        self.assertEqual(
            pkg_config(moved, "--cflags", "--libs", "coppa").stdout.strip(),
            f"-I{rel}/include -I{rel}/include/coppa -L{rel}/lib -lcoppa_ffi",
        )
        v = pkg_config(moved, "--validate", "coppa")
        self.assertEqual(v.returncode, 0, v.stdout + v.stderr)

    def test_prefix_is_written_verbatim(self) -> None:
        prefix = self.scratch() / "r&d|x\\y"
        r = install("--prefix", str(prefix), *self.lib_args())
        self.assertEqual(r.returncode, 0, r.stderr)
        pc = (prefix / "lib/pkgconfig/coppa.pc").read_text(encoding="utf-8")
        self.assertEqual(pc.splitlines()[0], f"prefix={prefix}")
        self.assertEqual(files_below(prefix), expected_files(self.major, self.minor))


@unittest.skipUnless(os.environ.get("COPPA_FFI_E2E") == "1", "set COPPA_FFI_E2E=1 to build and install coppa-ffi")
class EndToEnd(unittest.TestCase):
    """A real tools/ffi/install.sh build into an empty prefix (AC1, AC2, AC3, AC6, AC7)."""

    @classmethod
    def setUpClass(cls) -> None:
        # Asked for explicitly, so a missing tool fails instead of skipping.
        missing = [t for t in (*TOOLS, "c++") if not shutil.which(t)]
        assert platform.system() == "Linux" and not missing, f"COPPA_FFI_E2E=1 needs Linux and {missing}"
        cls._tmp = tempfile.TemporaryDirectory(prefix="coppa-ffi-e2e-")
        cls.tmp = Path(cls._tmp.name)
        cls.prefix = cls.tmp / "prefix"
        cls.major, cls.minor = header_abi()
        r = install("--prefix", str(cls.prefix))
        if r.returncode != 0:
            sys.stderr.write(r.stderr[-4000:])
        assert r.returncode == 0, f"install.sh exited {r.returncode}"
        cls.install_stdout = r.stdout
        # Sources are copied out of the repository, so -Icrates/coppa-ffi
        # cannot help the compiler find coppa.h.
        cls.src = cls.tmp / "src"
        cls.src.mkdir()
        shutil.copy2(LINK_LOOPBACK, cls.src / "link_loopback.c")
        shutil.copy2(INSTALLED_VERSION, cls.src / "installed_version.c")

    @classmethod
    def tearDownClass(cls) -> None:
        cls._tmp.cleanup()

    def pc(self, *args: str) -> list[str]:
        r = pkg_config(self.prefix, *args, "coppa")
        self.assertEqual(r.returncode, 0, r.stderr)
        return shlex.split(r.stdout)

    def compile(self, compiler: list[str], source: str, out: str, flags: list[str]):
        return run([*compiler, source, *flags, "-o", out], cwd=self.src, env=clean_env())

    def execute(self, program: str, with_lib_path: bool = True):
        env = clean_env(LD_LIBRARY_PATH=str(self.prefix / "lib")) if with_lib_path else clean_env()
        return run([str(self.src / program)], cwd=self.src, env=env, timeout=120)

    def test_pkg_config_build_and_run(self) -> None:
        flags = self.pc("--cflags", "--libs")
        compilers = {
            "link_loopback": ["cc", "-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror"],
            "link_loopback_cpp": ["c++", "-x", "c++", "-std=c++17", "-Wall", "-Wextra", "-Wpedantic", "-Werror"],
        }
        for out, compiler in compilers.items():
            with self.subTest(out):
                c = self.compile(compiler, "link_loopback.c", out, flags)
                self.assertEqual(c.returncode, 0, c.stderr)
                self.assertEqual(c.stderr, "", "the build printed warnings")
                self.assertIn(f"libcoppa_ffi.so.{self.major}", needed_of(self.src / out))
                r = self.execute(out)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn("N0BBB received 23 bytes", r.stdout)

    def test_pc_version_matches_library(self) -> None:
        modversion = pkg_config(self.prefix, "--modversion", "coppa").stdout.strip()
        self.assertEqual(modversion, release.read_version(REPO_ROOT / "Cargo.toml"))
        flags = [f'-DCOPPA_PC_VERSION="{modversion}"', *self.pc("--cflags", "--libs")]
        compilers = {
            "installed_version": ["cc", "-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror"],
            "installed_version_cpp": ["c++", "-x", "c++", "-std=c++17", "-Wall", "-Wextra", "-Wpedantic", "-Werror"],
        }
        for out, compiler in compilers.items():
            with self.subTest(out):
                c = self.compile(compiler, "installed_version.c", out, flags)
                self.assertEqual(c.returncode, 0, c.stderr)
                self.assertEqual(c.stderr, "")
                r = self.execute(out)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn(f"coppa_version={modversion} abi={self.major}.{self.minor}", r.stdout)

    def test_soname_and_links(self) -> None:
        lib = self.prefix / "lib"
        out = run(["readelf", "-d", str(lib / "libcoppa_ffi.so")], check=True).stdout
        self.assertEqual(self.major, 1, "the ticket's scenario names libcoppa_ffi.so.1")
        self.assertIn("Library soname: [libcoppa_ffi.so.1]", out)
        real = lib / f"libcoppa_ffi.so.{self.major}.{self.minor}"
        self.assertTrue(real.is_file() and not real.is_symlink())
        for name in (f"libcoppa_ffi.so.{self.major}", "libcoppa_ffi.so"):
            with self.subTest(name):
                self.assertTrue((lib / name).is_symlink())
                self.assertEqual(Path(os.path.realpath(lib / name)), real.resolve())
        self.assertTrue((lib / "libcoppa_ffi.a").is_file())

    def test_static_link_with_pkg_config_static(self) -> None:
        def to_archive(flags: list[str]) -> list[str]:
            return ["-l:libcoppa_ffi.a" if f == "-lcoppa_ffi" else f for f in flags]

        cflags = self.pc("--cflags")
        compiler = ["cc", "-std=c11", "-Wall", "-Wextra", "-Wpedantic", "-Werror"]
        c = self.compile(compiler, "link_loopback.c", "link_loopback_static", cflags + to_archive(self.pc("--static", "--libs")))
        self.assertEqual(c.returncode, 0, c.stderr)
        self.assertNotIn("undefined reference", c.stderr)
        needed = needed_of(self.src / "link_loopback_static")
        self.assertFalse([n for n in needed if n.startswith("libcoppa_ffi")], needed)
        r = self.execute("link_loopback_static", with_lib_path=False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("N0BBB received 23 bytes", r.stdout)
        # Control: without Libs.private the archive does not link.
        control = self.compile(compiler, "link_loopback.c", "link_loopback_control", cflags + to_archive(self.pc("--libs")))
        self.assertNotEqual(control.returncode, 0)
        self.assertIn("undefined reference", control.stderr)

    def test_libs_private_matches_rustc(self) -> None:
        # The same build install.sh ran: a no-op that replays rustc's note.
        cmd = [
            "cargo", "rustc", "--locked", "-p", "coppa-ffi", "--release", "--lib",
            "--target-dir", str(REPO_ROOT / "target" / "ffi-install"),
            "--", "-C", f"link-arg=-Wl,-soname,libcoppa_ffi.so.{self.major}", "--print", "native-static-libs",
        ]
        env = clean_env(CARGO_TERM_COLOR="never")
        env.pop("CARGO_BUILD_TARGET", None)
        r = run(cmd, cwd=REPO_ROOT, env=env)
        self.assertEqual(r.returncode, 0, r.stderr[-4000:])
        notes = re.findall(r"^note: native-static-libs: *(.*?)\s*$", r.stderr, re.M)
        self.assertTrue(notes, r.stderr[-4000:])
        fields = pc_fields(self.prefix / "lib/pkgconfig/coppa.pc")
        self.assertEqual(fields["Libs.private"], notes[-1])

    def test_in_tree_library_has_no_soname(self) -> None:
        for profile in ("debug", "release"):
            lib = REPO_ROOT / "target" / profile / "libcoppa_ffi.so"
            if lib.exists():
                with self.subTest(profile):
                    self.assertEqual(soname_of(lib), "", f"{lib} has a SONAME; the in-tree route would break")
        built = REPO_ROOT / "target" / "ffi-install" / "release" / "libcoppa_ffi.so"
        installed = self.prefix / "lib" / f"libcoppa_ffi.so.{self.major}.{self.minor}"
        self.assertEqual(installed.read_bytes(), built.read_bytes())


class Docs(unittest.TestCase):
    """The docs describe what shipped (AC10)."""

    def read(self, rel: str) -> str:
        return (REPO_ROOT / rel).read_text(encoding="utf-8")

    def test_docs_describe_the_install(self) -> None:
        mentions = {
            "tools/ffi/install.sh": (
                "docs/LIMITATIONS.md",
                "docs/tutorials/embedding.md",
                "docs/RELEASING.md",
                "crates/coppa-ffi/README.md",
                "CHANGELOG.md",
                "docs/DECISIONS/2026-12-24-c-library-install-and-developer-archives.md",
            ),
            "pkg-config --cflags --libs coppa": ("docs/tutorials/embedding.md",),
            "coppa-dev-<version>-<target>.tar.gz": (
                "docs/LIMITATIONS.md",
                "docs/tutorials/embedding.md",
                "docs/RELEASING.md",
            ),
            "Use the C library from C or C++": (
                "docs/tutorials/embedding.md",
                "docs/tutorials/getting-started.md",
            ),
        }
        for needle, files in mentions.items():
            for rel in files:
                with self.subTest(file=rel, needle=needle):
                    self.assertIn(needle, self.read(rel))
        for rel in (
            "docs/LIMITATIONS.md",
            "docs/DECISIONS/2026-11-03-c-abi-versioning.md",
            "docs/tutorials/embedding.md",
            "wiki/pages/c-ffi-and-python-link.md",
        ):
            with self.subTest(absent_in=rel):
                self.assertNotIn("There is no Linux SONAME", self.read(rel))


if __name__ == "__main__":
    unittest.main()
