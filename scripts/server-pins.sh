#!/usr/bin/env bash
# Writes core/src/cli/servers/pins.rs: the versions and digests of every
# language-server artifact `g-mesh servers install` downloads (ADR 0046).
# Every digest is read from its source, never typed:
#
#   - pyright and vtsls: each npm tarball's URL and sha512 `integrity`, from
#     plugins/python/package-lock.json and plugins/typescript/package-lock.json
#     (the same lockfiles the test suite installs with `npm ci`). Optional
#     packages (pyright's macOS-only `fsevents`) are left out.
#   - Node.js: the sha256 of each platform's archive (or `node.exe` on
#     Windows), from nodejs.org's SHASUMS256.txt for the pinned release.
#   - rust-analyzer: the sha256 GitHub publishes for each release asset
#     (`digest` in the releases API).
#
#   scripts/server-pins.sh           regenerate pins.rs (needs the network)
#   scripts/server-pins.sh --check   offline: fail unless pins.rs's npm pins
#                                    equal the two lockfiles
#
# Environment:
#   NODE_VERSION   Node release to pin, e.g. 22.24.0 (default: the newest
#                  release of major NODE_MAJOR in nodejs.org/dist/index.json)
#   NODE_MAJOR     default 22
#   RA_RELEASE     rust-analyzer release tag (default: the latest release)
#
# When SHASUMS256.txt.asc can be checked (`gpg` present with the Node release
# keys imported), a bad signature fails the run; otherwise the run says the
# signature was not checked.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PINS="$REPO_ROOT/core/src/cli/servers/pins.rs"

mode="write"
case "${1:-}" in
"") ;;
--check) mode=check ;;
-h | --help)
	sed -n '2,28p' "$0"
	exit 0
	;;
*)
	echo "server-pins: unknown argument '$1' (try --help)" >&2
	exit 2
	;;
esac

command -v python3 >/dev/null || {
	echo "server-pins: python3 is required" >&2
	exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

if [ "$mode" = write ]; then
	command -v curl >/dev/null || {
		echo "server-pins: curl is required to regenerate the pins" >&2
		exit 1
	}
	node_major="${NODE_MAJOR:-22}"
	node_version="${NODE_VERSION:-}"
	if [ -z "$node_version" ]; then
		curl -fsSL https://nodejs.org/dist/index.json -o "$work/index.json"
		node_version="$(python3 -I -c '
import json, sys
major = sys.argv[2]
releases = json.load(open(sys.argv[1]))
print(next(r["version"][1:] for r in releases if r["version"].startswith("v" + major + ".")))
' "$work/index.json" "$node_major")"
	fi
	curl -fsSL "https://nodejs.org/dist/v$node_version/SHASUMS256.txt" -o "$work/SHASUMS256.txt"
	if command -v gpg >/dev/null &&
		curl -fsSL "https://nodejs.org/dist/v$node_version/SHASUMS256.txt.asc" -o "$work/SHASUMS256.txt.asc"; then
		gpg_status=0
		gpg_out="$(gpg --batch --verify "$work/SHASUMS256.txt.asc" 2>&1)" || gpg_status=$?
		if [ "$gpg_status" -eq 0 ]; then
			echo "server-pins: SHASUMS256.txt signature verified" >&2
		elif [[ "$gpg_out" == *"No public key"* ]]; then
			echo "server-pins: SHASUMS256.txt signature NOT checked (Node release keys not imported)" >&2
		else
			echo "server-pins: SHASUMS256.txt has a BAD signature - refusing" >&2
			exit 1
		fi
	else
		echo "server-pins: SHASUMS256.txt signature NOT checked (no gpg)" >&2
	fi

	ra_api="https://api.github.com/repos/rust-lang/rust-analyzer/releases/latest"
	if [ -n "${RA_RELEASE:-}" ]; then
		ra_api="https://api.github.com/repos/rust-lang/rust-analyzer/releases/tags/$RA_RELEASE"
	fi
	curl -fsSL -H "Accept: application/vnd.github+json" "$ra_api" -o "$work/ra.json"
else
	node_version=""
fi

python3 -I - "$mode" "$REPO_ROOT" "$PINS" "$work" "$node_version" <<'PY'
import json
import os
import sys

mode, root, pins_path, work, node_version = sys.argv[1:6]

BEGIN = "// BEGIN npm pins"
END = "// END npm pins"


def npm_section():
    out = [BEGIN + " (from plugins/*/package-lock.json; `scripts/server-pins.sh --check` compares them)"]
    for const, lock, top in (
        ("PYRIGHT", "plugins/python/package-lock.json", "node_modules/pyright"),
        ("VTSLS", "plugins/typescript/package-lock.json", "node_modules/@vtsls/language-server"),
    ):
        packages = json.load(open(os.path.join(root, lock)))["packages"]
        out.append(f'pub(super) const {const}_VERSION: &str = "{packages[top]["version"]}";')
        out.append(f"pub(super) const {const}_PACKAGES: &[NpmPackage] = &[")
        for path, meta in sorted(packages.items()):
            if not path or meta.get("optional"):
                continue
            integrity = meta["integrity"]
            if not integrity.startswith("sha512-"):
                sys.exit(f"server-pins: {lock} {path} has no sha512 integrity: {integrity}")
            out.append(
                f'    NpmPackage {{ path: "{path}", url: "{meta["resolved"]}", integrity: "{integrity}" }},'
            )
        out.append("];")
    out.append(END)
    return "\n".join(out)


if mode == "check":
    text = open(pins_path).read()
    try:
        current = text[text.index(BEGIN) : text.index(END) + len(END)]
    except ValueError:
        sys.exit(f"server-pins: {pins_path} has no npm pins section")
    expected = npm_section()
    if current != expected:
        sys.exit(
            "server-pins: core/src/cli/servers/pins.rs disagrees with the package-lock.json files; "
            "run scripts/server-pins.sh and commit the result"
        )
    print("server-pins: npm pins equal the lockfiles")
    sys.exit(0)

NODE_TARGETS = [
    ("darwin-arm64", f"node-v{node_version}-darwin-arm64.tar.gz"),
    ("darwin-x64", f"node-v{node_version}-darwin-x64.tar.gz"),
    ("linux-arm64", f"node-v{node_version}-linux-arm64.tar.gz"),
    ("linux-x64", f"node-v{node_version}-linux-x64.tar.gz"),
    ("win-arm64", "win-arm64/node.exe"),
    ("win-x64", "win-x64/node.exe"),
]
shasums = {}
for line in open(os.path.join(work, "SHASUMS256.txt")):
    parts = line.split()
    if len(parts) == 2:
        shasums[parts[1]] = parts[0]

RA_TARGETS = [
    ("aarch64-apple-darwin", "rust-analyzer-aarch64-apple-darwin.gz"),
    ("x86_64-apple-darwin", "rust-analyzer-x86_64-apple-darwin.gz"),
    ("aarch64-unknown-linux-gnu", "rust-analyzer-aarch64-unknown-linux-gnu.gz"),
    ("x86_64-unknown-linux-gnu", "rust-analyzer-x86_64-unknown-linux-gnu.gz"),
    ("x86_64-unknown-linux-musl", "rust-analyzer-x86_64-unknown-linux-musl.gz"),
    ("aarch64-pc-windows-msvc", "rust-analyzer-aarch64-pc-windows-msvc.zip"),
    ("x86_64-pc-windows-msvc", "rust-analyzer-x86_64-pc-windows-msvc.zip"),
]
release = json.load(open(os.path.join(work, "ra.json")))
ra_tag = release["tag_name"]
assets = {a["name"]: a for a in release["assets"]}


def sha256_of_asset(name):
    asset = assets.get(name)
    if asset is None:
        sys.exit(f"server-pins: rust-analyzer {ra_tag} has no asset {name}")
    digest = asset.get("digest") or ""
    if not digest.startswith("sha256:"):
        sys.exit(f"server-pins: GitHub publishes no sha256 digest for {name}: {digest!r}")
    return digest[len("sha256:") :]


lines = [
    "//! Generated by `scripts/server-pins.sh`; do not edit by hand. Regenerate it",
    "//! to bump a server, and commit the result. `scripts/cut-release.sh` refuses",
    "//! a release whose npm pins differ from the lockfiles.",
    "",
    "use super::{NpmPackage, PinnedFile};",
    "",
    npm_section(),
    "",
    f'pub(super) const NODE_VERSION: &str = "{node_version}";',
    f'pub(super) const NODE_BASE_URL: &str = "https://nodejs.org/dist/v{node_version}/";',
    "pub(super) const NODE_FILES: &[PinnedFile] = &[",
]
for target, name in NODE_TARGETS:
    if name not in shasums:
        sys.exit(f"server-pins: SHASUMS256.txt for v{node_version} lists no {name}")
    lines.append(f'    PinnedFile {{ target: "{target}", name: "{name}", sha256: "{shasums[name]}" }},')
lines += [
    "];",
    "",
    f'pub(super) const RUST_ANALYZER_RELEASE: &str = "{ra_tag}";',
    f'pub(super) const RUST_ANALYZER_BASE_URL: &str = "https://github.com/rust-lang/rust-analyzer/releases/download/{ra_tag}/";',
    "pub(super) const RUST_ANALYZER_FILES: &[PinnedFile] = &[",
]
for target, name in RA_TARGETS:
    lines.append(f'    PinnedFile {{ target: "{target}", name: "{name}", sha256: "{sha256_of_asset(name)}" }},')
lines.append("];")

os.makedirs(os.path.dirname(pins_path), exist_ok=True)
with open(pins_path, "w") as f:
    f.write("\n".join(lines) + "\n")
print(f"server-pins: wrote {os.path.relpath(pins_path, root)} (node v{node_version}, rust-analyzer {ra_tag})")
PY
