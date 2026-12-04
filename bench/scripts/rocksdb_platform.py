#!/usr/bin/env python3
"""RocksDB is built here with what its own build finds on the host.

    python3 scripts/rocksdb_platform.py

RocksDB reads its platform from macros its own build defines after testing
the host: `build_tools/build_detect_platform`, which its makefile runs, and
the same tests in its CMake file. `librocksdb-sys` defines a few of them and
not the rest, so the suite's RocksDB was a build nobody ships: on macOS its
log's sync was `fsync`, which leaves the write in the drive's cache, where
the engine's and LMDB's are `fcntl(F_FULLFSYNC)` (`HAVE_FULLFSYNC`); on Linux
it preallocated no file and charged its caches the bytes it asked for rather
than the bytes it was given. `bench/.cargo/config.toml` gives RocksDB the
rest, and this script holds that list to RocksDB's own detection, run on the
host from the vendored tree at the version `Cargo.lock` pins.

Every macro the detection defines is in the host target's `CXXFLAGS_*` or is
one `librocksdb-sys` defines itself (`CRATE`, each name checked against its
build script), and every RocksDB macro in those flags is one the detection
defines: a macro this host's RocksDB does not find is refused there as one it
finds is required. Every other token of the detection's is one this script
has read: the one the config also carries (`-faligned-new`, the C++ feature
`HAVE_ALIGNED_NEW` names), the crate's own standard, a warning, the target's
deployment version that `cc` sets for every library of the binary, or one
held to the suite's one code-generation policy (`POLICY`). Any other is
refused, whatever its prefix, so a new one is read before it is taken or
left. The libraries the suite does not link are left out of the detection,
each by a switch the detection is checked to read.

The comparison is held to failing on its own inputs first, each run: the
flags short of one macro, with one macro the host does not find, and the
detection's own line with a flag the script has not read, read through the
same parse.

Exit 0 with the macros named, 1 where the flags and the detection differ, 2
where the detection did not run.
"""
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent

# The macros `librocksdb-sys` defines itself, by the host's OS; each is
# held to appearing in its build script below.
CRATE = {
    "Linux": {"OS_LINUX", "ROCKSDB_PLATFORM_POSIX", "ROCKSDB_LIB_IO_POSIX", "ROCKSDB_SCHED_GETCPU_PRESENT"},
    "Darwin": {"OS_MACOSX", "ROCKSDB_PLATFORM_POSIX", "ROCKSDB_LIB_IO_POSIX"},
}

# Flags RocksDB's build adds that are code generation, which the suite holds
# to one policy for every engine (`.cargo/config.toml`): `-fno-builtin-memcmp`
# on Linux under GCC would also reach FASTER's key compare through the shared
# C++ flags.
POLICY = {"-fno-builtin-memcmp"}

# The flags of the detection the config carries that are not macros.
FEATURES = {"-faligned-new"}

# The detection's tokens that change no instruction of the suite's build:
# the standard `librocksdb-sys` gives every file itself (checked against its
# build script), a warning, and the macOS deployment version, which `cc` sets
# for every C and C++ library of the binary from the target.
CRATE_STD = "-std=c++17"
WARNINGS = {"-Wshorten-64-to-32"}
DEPLOYMENT = re.compile(r"-mmacosx-version-min=[0-9.]+")

# What the suite does not link, kept out of the detection: each by its
# `ROCKSDB_DISABLE_*` switch, and io_uring by the one switch the detection
# reads for it (`librocksdb-sys` builds without its `io-uring` feature).
DISABLED = [
    "SNAPPY", "GFLAGS", "ZLIB", "BZIP", "LZ4", "ZSTD", "NUMA", "TBB", "JEMALLOC",
    "TCMALLOC", "MEMKIND", "BENCHMARK", "BACKTRACE",
]
SWITCHES = {f"ROCKSDB_DISABLE_{d}": "1" for d in DISABLED} | {"ROCKSDB_USE_IO_URING": "0"}


def fail(code, msg):
    print(f"rocksdb_platform: {msg}", file=sys.stderr)
    sys.exit(code)


def vendored():
    lock = (HERE / "Cargo.lock").read_text()
    m = re.search(r'name = "librocksdb-sys"\nversion = "([^"]+)"', lock)
    if not m:
        fail(2, "no librocksdb-sys in Cargo.lock")
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    found = sorted(home.glob(f"registry/src/*/librocksdb-sys-{m.group(1)}"))
    if not found:
        fail(2, f"librocksdb-sys {m.group(1)} is not in the registry; build the suite first")
    return found[0]


def host_target():
    out = subprocess.run(["rustc", "-vV"], check=True, stdout=subprocess.PIPE, text=True).stdout
    return re.search(r"^host: (\S+)", out, re.M).group(1)


def config_flags(target):
    text = (HERE / ".cargo" / "config.toml").read_text()
    key = "CXXFLAGS_" + target.replace("-", "_")
    m = re.search(rf'^{key} = "([^"]*)"', text, re.M)
    if not m:
        fail(2, f"{key} is not in .cargo/config.toml")
    return m.group(1).split()


def detect(crate_dir):
    """The line of C++ flags RocksDB's own build gives the host."""
    env = {k: v for k, v in os.environ.items() if k not in ("CFLAGS", "CXXFLAGS", "LDFLAGS")}
    env.update(SWITCHES)
    env.update({"PORTABLE": "1", "CC": "cc", "CXX": "c++"})
    script = crate_dir / "rocksdb" / "build_tools" / "build_detect_platform"
    # A switch the detection no longer reads leaves its library detected.
    text = script.read_text()
    for name in sorted(SWITCHES):
        if f"${name}" not in text:
            fail(2, f"the detection does not read {name}; the switch list is stale")
    with tempfile.TemporaryDirectory() as d:
        out = Path(d) / "make_config.mk"
        r = subprocess.run(["bash", str(script), str(out)], cwd=d, env=env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        if r.returncode != 0 or not out.exists():
            fail(2, f"the detection did not run (exit {r.returncode}): {r.stderr.strip()[-500:]}")
        m = re.search(r"^PLATFORM_CXXFLAGS=(.*)$", out.read_text(), re.M)
    if not m:
        fail(2, "the detection wrote no PLATFORM_CXXFLAGS")
    return m.group(1)


def parse(line):
    """The detection's tokens, less those that change no instruction."""
    return [t for t in line.split()
            if t != CRATE_STD and t not in WARNINGS and not DEPLOYMENT.fullmatch(t)]


def macro(flag):
    return flag[2:].split("=", 1)[0]


def verdict(detected, flags, crate):
    """(required and missing, given and not detected, detected and unread)."""
    det_macros = {macro(t) for t in detected if t.startswith("-D")}
    given_macros = {macro(t) for t in flags if t.startswith("-D")}
    missing = sorted(det_macros - given_macros - crate)
    missing += sorted(f for f in FEATURES & set(detected) if f not in flags)
    # The config's own macros that are not RocksDB's platform's are the
    # policy's (`_FORTIFY_SOURCE`), never compared.
    ours = {m for m in given_macros if m.startswith(("ROCKSDB_", "HAVE_"))}
    extra = sorted(ours - det_macros)
    extra += sorted(f for f in FEATURES & set(flags) if f not in detected)
    unread = sorted(t for t in detected if not t.startswith("-D") and t not in FEATURES | POLICY)
    return missing, extra, unread


def held_to_failing(line, flags, crate):
    """The comparison fails on each kind of difference it is for."""
    detected = parse(line)
    required = [t for t in detected if t.startswith("-D") and macro(t) not in crate]
    if not required:
        fail(2, "the detection named no macro of its own to require")
    short = [t for t in flags if macro(t) != macro(required[0]) or not t.startswith("-D")]
    if not verdict(detected, short, crate)[0]:
        fail(1, f"the comparison passed flags short of {required[0]}")
    if not verdict(detected, flags + ["-DROCKSDB_NOT_ON_THIS_HOST"], crate)[1]:
        fail(1, "the comparison passed a macro the detection does not define")
    for unread in ("-fsomething-unread", "-msomething-unread", "-Isomewhere", "-pthread"):
        if not verdict(parse(f"{line} {unread}"), flags, crate)[2]:
            fail(1, f"the comparison passed a detected {unread} it has not read")


def main():
    system = os.uname().sysname
    if system not in CRATE:
        fail(2, f"no list of the crate's own macros for {system}")
    crate_dir = vendored()
    build_rs = (crate_dir / "build.rs").read_text()
    for name in sorted(CRATE[system]):
        if f'config.define("{name}"' not in build_rs:
            fail(1, f"librocksdb-sys's build script no longer defines {name}; CRATE is stale")
    if f'"{CRATE_STD}"' not in build_rs:
        fail(1, f"librocksdb-sys's build script no longer gives {CRATE_STD}")
    target = host_target()
    line = detect(crate_dir)
    detected = parse(line)
    if not any(macro(t).startswith("OS_") for t in detected if t.startswith("-D")):
        fail(2, f"the detection named no OS: {detected}")
    flags = config_flags(target)
    held_to_failing(line, flags, CRATE[system])
    missing, extra, unread = verdict(detected, flags, CRATE[system])
    if missing or extra or unread:
        for what, names in [
            ("RocksDB's own build gives this host, and the config does not", missing),
            ("the config gives, and RocksDB's own build does not find on this host", extra),
            ("RocksDB's own build adds, and this script has not read", unread),
        ]:
            if names:
                print(f"rocksdb_platform: {what}: {' '.join(names)}", file=sys.stderr)
        sys.exit(1)
    given = sorted(macro(t) for t in flags if t.startswith("-D") and macro(t).startswith(("ROCKSDB_", "HAVE_")))
    left = sorted(POLICY & set(detected))
    print(f"rocksdb_platform: {target}: RocksDB's own build's macros, given: {' '.join(given)}"
          + (f"; left to the policy: {' '.join(left)}" if left else ""))


if __name__ == "__main__":
    main()
