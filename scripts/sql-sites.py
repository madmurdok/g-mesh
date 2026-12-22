#!/usr/bin/env python3
"""SQL statements written outside the index's own modules (core/src, core-index/src, core-base/src,
core-embed/src, core-mcp/src).

A site is a string literal whose first non-whitespace text is an SQL keyword (SELECT, INSERT,
UPDATE, DELETE, CREATE, DROP, ALTER, PRAGMA, WITH, REPLACE, ATTACH, DETACH, BEGIN, SAVEPOINT,
RELEASE), whose opening quote is on a line that is neither test code nor a comment, in a file
outside `storage/`, `graph/`, `link/` and
`model/`. The keyword may follow a newline or a `\\` line continuation after the opening quote, and
the site is attributed to the line of the opening quote. Keywords are uppercase only: lowercase
would match prose such as "update the index". Test code is `module-cycles.py`'s rule: files under `tests/` or `testdata/`, files named
`tests.rs`, `*_tests.rs`, `*_test.rs`, and `#[cfg(test)]` items in other files.

Each `--src` root is scanned (default: the three crates' `src`); the owner modules and test files
are judged by the path relative to that root, and a file is reported by its path relative to the
roots' common directory (the repository for the default, the root itself for a single `--src`).

Prints `count path` per file with a site, then the total. With `--check ALLOW` it also compares
each file's count with ALLOW, whose lines read `path count  # reason` (`#` starts a comment), and
exits 1 when a file with sites is not listed, when a count is above its allowance, or when it is
below it: a lowered count must be recorded by lowering the allowance, so the list only goes down.
"""

import argparse
import importlib.util
import os
import re
import sys

OWNERS = ("storage", "graph", "link", "model")
# Crate directories whose top-level modules are never the index's own, whatever their names:
# g-mesh-embed's `model` is the embedding model.
NOT_OWNER_CRATES = ("core-embed",)
SQL = re.compile(
    r'(?:\s|\\\r?\n)*(SELECT|INSERT|UPDATE|DELETE|CREATE|DROP|ALTER|PRAGMA|WITH|REPLACE|ATTACH|DETACH|BEGIN|SAVEPOINT|RELEASE)\b'
)


def load_module_cycles():
    here = os.path.dirname(os.path.abspath(__file__))
    spec = importlib.util.spec_from_file_location("module_cycles", os.path.join(here, "module-cycles.py"))
    if spec is None or spec.loader is None:
        sys.exit("sql-sites: cannot load module-cycles.py next to this script")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def mask(src, literals=None):
    """Blank comments and the bodies of string and char literals, keeping every newline and the
    quotes, so a masked line is code only and lines up with the original. When `literals` is a
    list, each string literal's `(offset of its opening quote or prefix, body start, body end)` is
    appended to it."""
    out = list(src)
    n = len(src)

    def blank(a, b):
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    i = 0
    while i < n:
        c = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i)
            j = n if j < 0 else j
            blank(i, j)
            i = j
            continue
        if src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        starts_ident = i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")
        raw = re.match(r'b?r(#*)"', src[i : i + 260]) if c in "rb" and starts_ident else None
        if raw:
            end = '"' + raw.group(1)
            j = src.find(end, i + raw.end())
            j = n if j < 0 else j + len(end)
            blank(i + raw.end(), j - len(end))
            if literals is not None:
                literals.append((i, i + raw.end(), max(j - len(end), i + raw.end())))
            i = j
            continue
        if c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            blank(i + 1, j)
            if literals is not None:
                literals.append((i, i + 1, min(j, n)))
            i = min(j + 1, n)
            continue
        if c == "'":
            char = re.match(r"'(\\u\{[0-9a-fA-F]+\}|\\.|[^\\'])'", src[i : i + 12])
            if char:
                blank(i + 1, i + char.end() - 1)
                i += char.end()
                continue
        i += 1
    return "".join(out)


def count_sites(src_roots):
    """`{path relative to the roots' common directory: number of sites}` for every file with at least one."""
    cycles = load_module_cycles()
    roots = [os.path.abspath(root) for root in src_roots]
    for root in roots:
        if not os.path.isdir(root):
            sys.exit(f"sql-sites: {root} is not a directory")
    base = os.path.commonpath(roots)
    counts = {}
    for src_root in roots:
        owners = () if os.path.basename(os.path.dirname(src_root)) in NOT_OWNER_CRATES else OWNERS
        for dirpath, _, files in os.walk(src_root):
            for name in files:
                if not name.endswith(".rs"):
                    continue
                path = os.path.join(dirpath, name)
                rel = os.path.relpath(path, src_root)
                top = rel.split(os.sep)[0]
                if top.removesuffix(".rs") in owners or cycles.is_test_file(rel):
                    continue
                with open(path, encoding="utf-8") as f:
                    src = f.read()
                literals = []
                live = cycles.strip_cfg_test(mask(src, literals)).split("\n")
                if len(live) != src.count("\n") + 1:
                    sys.exit(f"sql-sites: masking changed the line count of {rel}")
                n = 0
                for start, body, end in literals:
                    line = src.count("\n", 0, start)
                    if live[line].strip() and SQL.match(src, body, end):
                        n += 1
                if n:
                    counts[os.path.relpath(path, base).replace(os.sep, "/")] = n
    return counts


def read_allow(path):
    """`{path: allowance}` from an allow file; exits on a malformed or repeated line."""
    allow = {}
    with open(path, encoding="utf-8") as f:
        for number, line in enumerate(f, 1):
            text = line.split("#", 1)[0].strip()
            if not text:
                continue
            parts = text.split()
            if len(parts) != 2 or not parts[1].isdigit():
                sys.exit(f"sql-sites: {path}:{number}: expected `path count  # reason`, got {line.rstrip()!r}")
            if parts[0] in allow:
                sys.exit(f"sql-sites: {path}:{number}: {parts[0]} is listed twice")
            allow[parts[0]] = int(parts[1])
    return allow


def check(counts, allow):
    """The violations of `allow` by `counts`, one message each."""
    problems = []
    for rel in sorted(set(counts) | set(allow)):
        found, allowed = counts.get(rel, 0), allow.get(rel)
        if allowed is None:
            problems.append(f"{rel}: {found} SQL site(s), not in the allow list (move them to graph/ or storage/)")
        elif found > allowed:
            problems.append(f"{rel}: {found} SQL site(s), allowed {allowed} (move the new ones to graph/ or storage/)")
        elif found < allowed:
            problems.append(f"{rel}: {found} SQL site(s), allowed {allowed} (lower the allowance to {found})")
    return problems


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument(
        "--src",
        action="append",
        help="a crate src dir; repeatable (default: core/src, core-index/src, core-base/src, core-embed/src and core-mcp/src)",
    )
    ap.add_argument("--check", metavar="ALLOW", help="fail unless every file's count equals its allowance in ALLOW")
    args = ap.parse_args()

    roots = args.src or [os.path.join(here, "..", crate, "src") for crate in ("core", "core-index", "core-base", "core-embed", "core-mcp")]
    counts = count_sites(roots)
    for rel, n in sorted(counts.items(), key=lambda item: (-item[1], item[0])):
        print(f"{n} {rel}")
    print(f"total {sum(counts.values())}")
    if args.check:
        problems = check(counts, read_allow(args.check))
        for problem in problems:
            print(f"sql-sites: {problem}", file=sys.stderr)
        if problems:
            sys.exit(1)


if __name__ == "__main__":
    main()
