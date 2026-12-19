#!/usr/bin/env bash
# Deletes the `*.rcgu.o` files that no current executable or dylib of
# <target>/debug references, in both cargo layouts:
# - cargo before 1.100: objects and test binaries in <target>/debug/deps;
# - cargo 1.100 and later: each unit's objects and binary in
#   <target>/debug/build/<pkg>/<unit>/out.
# A target used by both toolchains holds both, and both are pruned.
#
#   scripts/prune-stale-objects.sh [--dry-run]
#
# Why: under macOS's default `split-debuginfo=unpacked`, every recompile of a
# crate writes a new set of `.rcgu.o` (new per-compilation suffix) next to the
# old one, and neither cargo nor rustc deletes the old set. Linked Mach-O files
# keep debug-map (N_OSO) entries naming the objects of their own build; that
# is where backtraces get file:line. So the objects some executable names are
# kept, exactly, and everything else is a leftover. See
# docs/results/gm-538-deps-growth.md.
#
# Honours CARGO_TARGET_DIR and CARGO_BUILD_BUILD_DIR (a separate build dir,
# where deps/ and build/ then live; its only template resolved is
# `{workspace-root}`). Holds cargo's locks while it works:
# <target>/debug/.cargo-lock, plus <build-dir>/debug/.cargo-build-lock when the
# build dir is separate. A target a cargo build is using is left untouched
# (objects of a compile that has not linked yet look unreferenced), and a build
# started meanwhile waits. A universal (fat) file in a unit's out dir is skipped
# with a warning and that unit's objects are all kept. On other operating
# systems it does nothing.
set -euo pipefail

dry_run=0
case "${1:-}" in
"") ;;
--dry-run) dry_run=1 ;;
*)
	echo "usage: scripts/prune-stale-objects.sh [--dry-run]" >&2
	exit 2
	;;
esac

if [ "$(uname -s)" != Darwin ]; then
	echo "prune-stale-objects: not macOS, nothing to do"
	exit 0
fi

cd "$(dirname "$0")/.."
target="${CARGO_TARGET_DIR:-target}"
build_dir="${CARGO_BUILD_BUILD_DIR:-$target}"
build_dir="${build_dir//\{workspace-root\}/$PWD}"
case "$build_dir" in
*"{"*)
	echo "prune-stale-objects: cannot resolve CARGO_BUILD_BUILD_DIR=$build_dir, nothing deleted"
	exit 0
	;;
esac
if [ ! -d "$build_dir/debug/deps" ] && [ ! -d "$build_dir/debug/build" ]; then
	echo "prune-stale-objects: no $build_dir/debug/deps or $build_dir/debug/build, nothing to do"
	exit 0
fi

exec python3 - "$target/debug" "$build_dir/debug" "$dry_run" <<'PY'
import fcntl
import mmap
import os
import re
import struct
import sys

debug, build_debug, dry_run = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
split = os.path.realpath(debug) != os.path.realpath(build_debug)
deps = os.path.join(build_debug, "deps")
build = os.path.join(build_debug, "build")
MH_MAGIC_64 = b"\xcf\xfa\xed\xfe"
FAT_MAGICS = (b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca")
LC_SYMTAB = 0x2
N_OSO = 0x66
SKIP_EXT = (".o", ".d", ".rlib", ".rmeta")
UNIT = re.compile(r"[0-9a-f]{16}")

# cargo holds .cargo-lock in the artifact dir and .cargo-build-lock in a
# separate build dir for a whole build. Both are held until the process exits.
locks = [(debug, ".cargo-lock")] + ([(build_debug, ".cargo-build-lock")] if split else [])
for d, name in locks:
    os.makedirs(d, exist_ok=True)
    fd = os.open(os.path.join(d, name), os.O_RDWR | os.O_CREAT, 0o644)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f"prune-stale-objects: a cargo build is using {d} ({name} is held), nothing deleted")
        sys.exit(0)


def unit_out_dirs():
    """<build>/<pkg>/<unit>/out of cargo 1.100+, each beside its fingerprint dir.

    Older cargo's build-script dirs (<build>/<pkg>-<hash>/out) never match."""
    if not os.path.isdir(build):
        return []
    found = []
    for pkg in os.scandir(build):
        if not pkg.is_dir(follow_symlinks=False):
            continue
        for unit in os.scandir(pkg.path):
            if not UNIT.fullmatch(unit.name) or not unit.is_dir(follow_symlinks=False):
                continue
            out = os.path.join(unit.path, "out")
            if os.path.isdir(out) and os.path.isdir(os.path.join(unit.path, "fingerprint")):
                found.append(out)
    return sorted(found)


def object_key(path):
    """An object's identity: `deps/<name>` or `build/<pkg>/<unit>/out/<name>`.

    Only the trailing components, so a reference still matches when the target
    dir was copied or moved after linking. None for any other location."""
    parts = path.split("/")
    if len(parts) >= 2 and parts[-2] == "deps":
        return ("deps", parts[-1])
    if len(parts) >= 5 and parts[-2] == "out" and parts[-5] == "build" and UNIT.fullmatch(parts[-3]):
        return ("out", parts[-4], parts[-3], parts[-1])
    return None


def oso_paths(path):
    """The N_OSO strings of a thin 64-bit little-endian Mach-O file."""
    with open(path, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
        ncmds = struct.unpack_from("<I", m, 16)[0]
        off = 32
        for _ in range(ncmds):
            cmd, size = struct.unpack_from("<II", m, off)
            if cmd == LC_SYMTAB:
                symoff, nsyms, stroff, _ = struct.unpack_from("<IIII", m, off + 8)
                break
            off += size
        else:
            return []
        table = m[symoff : symoff + nsyms * 16]
        types = table[4::16]  # n_type of every nlist_64 entry
        out = []
        i = types.find(N_OSO)
        while i != -1:
            strx = struct.unpack_from("<I", table, i * 16)[0]
            start = stroff + strx
            out.append(m[start : m.find(b"\0", start)].decode("utf-8", "replace"))
            i = types.find(N_OSO, i + 1)
        return out


outs = unit_out_dirs()
seen = set()
seen_dirs = set()
scanned = 0
referenced = set()
protected = set()  # unit out dirs holding a file this script cannot read
roots = [debug, os.path.join(debug, "examples"), build_debug, deps, os.path.join(build_debug, "examples")]
for d in roots + outs:
    if not os.path.isdir(d) or os.path.realpath(d) in seen_dirs:
        continue
    seen_dirs.add(os.path.realpath(d))
    for entry in os.scandir(d):
        if entry.name.endswith(SKIP_EXT) or not entry.is_file(follow_symlinks=False):
            continue
        st = entry.stat(follow_symlinks=False)
        if (st.st_dev, st.st_ino) in seen:  # debug/<bin> hardlinks deps/<bin>-<hash>
            continue
        seen.add((st.st_dev, st.st_ino))
        with open(entry.path, "rb") as f:
            magic = f.read(4)
        if magic in FAT_MAGICS:
            # 0xcafebabe is also a Java class file; a build script may write either into its out dir.
            if d in outs:
                print(
                    f"prune-stale-objects: warning: skipped universal or class file {entry.path}; "
                    f"keeping every object in {d}",
                    file=sys.stderr,
                )
                protected.add(d)
                continue
            sys.exit(f"prune-stale-objects: universal binary {entry.path} is not supported; nothing deleted")
        if magic != MH_MAGIC_64:
            continue
        scanned += 1
        for p in oso_paths(entry.path):
            # Only loose objects: an `x.rlib(member.o)` entry is read from the rlib.
            if "(" not in p:
                key = object_key(p)
                if key is not None:
                    referenced.add(key)


def prune(dirs, label):
    """Deletes the unreferenced `.rcgu.o` in `dirs` and prints one summary line."""
    objects = [os.path.join(d, e.name) for d in dirs for e in os.scandir(d) if e.name.endswith(".rcgu.o")]
    stale = [p for p in objects if object_key(p) not in referenced and os.path.dirname(p) not in protected]
    deleted = 0
    if not dry_run:
        for p in stale:
            try:
                os.unlink(p)
                deleted += 1
            except FileNotFoundError:
                pass
    print(
        f"prune-stale-objects: {scanned} Mach-O files scanned, {len(objects)} .rcgu.o in {label}: "
        f"{len(objects) - len(stale)} referenced, {len(stale)} stale, {deleted} deleted"
        + (" (dry run)" if dry_run else "")
    )


if os.path.isdir(deps):
    prune([deps], deps)
if outs:
    prune(outs, os.path.join(build, "<pkg>/<unit>/out"))
if not os.path.isdir(deps) and not outs:
    print(f"prune-stale-objects: no {deps} and no {build}/<pkg>/<unit>/out, nothing to do")
PY
