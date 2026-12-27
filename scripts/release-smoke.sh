#!/usr/bin/env bash
#
# GM-333: runs a freshly staged release artifact for real, on the runner that
# just built it, instead of trusting that a green `cargo build` means the
# thing works.
#
# `build_one()` in scripts/build-targets.sh already runs `--version` and
# `plugins list` against the staged binary whenever this machine can execute
# it (which, in the release matrix, is always - natively, or for x86_64 macOS
# under Rosetta on the arm64 runner, GM-613). That proves the binary starts and that it *sees* the
# plugins staged beside it. It does not spawn a single plugin process, index
# a single file, or touch the index this binary is meant to serve - the exact
# gap GM-206 found by doing this once, by hand, on one platform.
#
# This closes that gap by running `<staged binary> reindex` against
# scripts/release-smoke-fixture, an in-tree fixture with one small file per
# published plugin, in a subdirectory named after its language (see that
# directory's own README for why one file per language, not one file total).
# The bundled leg copies only the subdirectories of `build-targets.sh
# --bundled` languages, the plugin-asset leg those of every `--plugins`
# language. A real reindex:
#   - spawns every bundled plugin's one-shot bulk-index process for real
#     (core/src/daemon/bulk_index.rs's `run`). Since ADR 0021 a language whose
#     plugin fails to spawn or exits non-zero is dropped from the index rather
#     than failing the walk, and `reindex` reports that as exit status 2
#     ("<language> failed to index and is not in the index"), which this
#     script treats as a failure like any other non-zero status. The JS/TS
#     plugin's binary is additionally required up front (GM-326; see the
#     staged-files check below), so its absence is named before the reindex
#     and the embedding backfill it runs are paid for;
#   - has each plugin actually parse its own fixture file and emit nodes and
#     edges over the same NDJSON protocol a real project's index is built
#     from;
#   - writes those nodes and edges into a real SQLite index the same code
#     path a user's first index would use.
#
# `g-mesh reindex`'s own output has no per-language breakdown - its
# `BulkIndexSummary` (core/src/daemon/bulk_index.rs) is one project-wide
# aggregate - so this script's primary assertion (both counts non-zero) proves
# *something* extracted *something*, not that every one of the four languages
# individually did. So this also queries the index directly and checks each
# language contributed at least one node of its own - see the per-language
# section below and scripts/release-smoke-fixture/README.md for the full
# argument. The query runs through the `sqlite3` CLI where it is on PATH (the
# macOS and Ubuntu runner images), and otherwise through Python's standard
# `sqlite3` module (the Windows image has Python but no `sqlite3` CLI). Only
# when neither is available is the check skipped, and the log says so.
#
# Deliberately NOT run: `g-mesh model fetch`. GM-206 measured that at ~614MiB
# per platform per release - four downloads of the same ~614MiB per release to
# re-answer a question that varies only in the one thing that is linked
# identically on every target (rustls with bundled roots; see
# .github/workflows/release.yml's header on `ort`/`ring`). Re-test it by hand
# if the TLS or certificate story changes, not on every release.
#
# Both legs pin discovery to their stage's `plugins/`
# (G_MESH_PLUGIN_ROOTS_OVERRIDE). With an asset directory, a second leg runs
# the same reindex from the per-plugin release assets instead of the bundled
# plugins: a copy of the stage with `plugins/` emptied, then every plugin
# asset build-targets.sh names for <target> unpacked into it. Only the reindex honors that
# override - `plugins list` does not, and on a binary built in a checkout it
# always lists the checkout's own plugins - so discovery is proven by the
# reindex itself: with every other root replaced by the override, a language
# whose asset holds no usable manifest is reported as "<language> has no
# plugin installed" for its fixture file, and both legs fail on that line.
# That holds even where the per-language check is skipped.
#
# Usage: scripts/release-smoke.sh <stage_dir> <target> [<asset_dir>]
#   stage_dir  the unpacked staging directory build-targets.sh leaves on disk
#              after packaging, e.g. dist/g-mesh-v2.7.0-x86_64-apple-darwin
#              (get it with `bash scripts/build-targets.sh --stage-dir
#              <target>` so the path is computed the one way this repo
#              computes it, not retyped here)
#   target     the Rust target triple: decides the binary's name (g-mesh vs
#              g-mesh.exe) and which plugin assets the second leg unpacks
#   asset_dir  optional: the directory holding the plugin assets (dist/);
#              when given, the plugin-asset leg runs after the bundled one

set -euo pipefail

die() {
	echo "release-smoke: $*" >&2
	exit 1
}

log() {
	echo "==> release-smoke: $*"
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIXTURE_DIR="$SCRIPT_DIR/release-smoke-fixture"

# How the per-language check queries an index: the `sqlite3` CLI, else a
# Python whose standard `sqlite3` module imports, else nothing (empty). The
# Python candidate is run, not just looked up, because on Windows `python3`
# can be the Store's stub that only prints an install hint.
sqlite_via=""
if command -v sqlite3 >/dev/null 2>&1; then
	sqlite_via="sqlite3"
else
	for py in python3 python; do
		if command -v "$py" >/dev/null 2>&1 && "$py" -I -c 'import sqlite3' >/dev/null 2>&1; then
			sqlite_via="$py"
			break
		fi
	done
fi

# Prints the result of one-value query $2 against index $1. Under Git Bash
# the MSYS runtime turns $1's POSIX path into a Windows one for a native
# python.exe, so no conversion is needed here.
sqlite_scalar() {
	if [ "$sqlite_via" = "sqlite3" ]; then
		sqlite3 "$1" "$2"
	else
		"$sqlite_via" -I -c 'import sqlite3, sys
sys.stdout.write(str(sqlite3.connect(sys.argv[1]).execute(sys.argv[2]).fetchone()[0]))' "$1" "$2"
	fi
}

if [ $# -ne 2 ] && [ $# -ne 3 ]; then
	die "usage: release-smoke.sh <stage_dir> <target> [<asset_dir>]"
fi

[ -d "$1" ] || die "staged directory not found: $1 (did the packaging step run first?)"
# Resolved to an absolute path up front: this script later `cd`s into a
# scratch fixture copy before invoking the binary, and a relative stage_dir
# (a caller passing `dist/...` instead of an absolute path) would silently
# stop resolving the moment that `cd` happens - caught by hand while testing
# this against a real local build, where it failed exactly that way.
stage_dir="$(cd "$1" && pwd)"
target="$2"
asset_dir=""
if [ $# -eq 3 ]; then
	[ -d "$3" ] || die "asset directory not found: $3"
	asset_dir="$(cd "$3" && pwd)"
fi

bin_name="g-mesh"
case "$target" in
*-windows-*) bin_name="g-mesh.exe" ;;
esac

bin="$stage_dir/$bin_name"
# GM-326: the JS/TS plugin is a cargo binary staged beside its manifest, and
# is required here with the core binary, on every platform. Without it the
# reindex below would still fail (exit 2, see this script's header), but only
# after a full walk and embedding backfill, and with the cause buried in its
# output.
ts_plugin_bin="$stage_dir/plugins/typescript/g-mesh-plugin-typescript${bin_name#g-mesh}"
for staged in "$bin" "$ts_plugin_bin"; do
	[ -f "$staged" ] || die "staged binary not found: $staged (did the packaging step run first?)"
done
[ -d "$FIXTURE_DIR" ] || die "fixture directory not found: $FIXTURE_DIR"

# A scratch copy of the fixture, so this never writes into the tracked
# checkout, plus a scratch G_MESH_HOME (the documented override -
# core/src/paths.rs's HOME_ENV), so this run's project state lands somewhere
# this script can find it afterward without reimplementing g-mesh's own
# project-path hashing (core/src/paths/state_dir.rs's `project_dir`), and
# never touches a real developer's or runner's actual ~/.g-mesh.
work="$(mktemp -d "${TMPDIR:-/tmp}/g-mesh-release-smoke.XXXXXX")"
trap 'rm -rf "$work"' EXIT

# The extension of language $1's fixture file.
fixture_ext() {
	case "$1" in
	typescript) echo ts ;;
	go) echo go ;;
	rust) echo rs ;;
	python) echo py ;;
	gdscript) echo gd ;;
	*) die "no fixture extension known for plugin language '$1'" ;;
	esac
}

# Reindexes a fresh copy of the fixture with the binary in stage $1, under a
# fresh G_MESH_HOME, and requires a non-empty graph (and, where sqlite3 is
# available, nodes from every language). $2 names the leg in the log and
# scratch dirs; the remaining arguments are the leg's plugin languages, and
# only their fixture subdirectories are copied: a file of a language the leg
# has no plugin for would make reindex print "has no plugin installed".
smoke_reindex() {
	local stage="$1" leg="$2"
	shift 2
	local bin="$stage/$bin_name"
	local project_dir home_dir output status counts_line nodes edges db ext count lang exts=()
	project_dir="$work/$leg/project"
	home_dir="$work/$leg/home"
	mkdir -p "$project_dir" "$home_dir"
	for lang in "$@"; do
		[ -d "$FIXTURE_DIR/$lang" ] || die "fixture directory not found: $FIXTURE_DIR/$lang"
		cp -R "$FIXTURE_DIR/$lang" "$project_dir/"
		exts+=("$(fixture_ext "$lang")")
	done

	# Discovery is pinned to the stage's own plugins/: otherwise a plugin
	# missing from the stage would be found in ~/.g-mesh/plugins/ or in the
	# checkout this binary was built from, and the leg would pass without it.
	# The checkout root also holds the optional plugins, whose manifests point
	# beside the staged binary, where the bundled leg has no such binary; and
	# every discovered plugin is spawned, whether or not it has files.
	local roots_override="$stage/plugins"
	if command -v cygpath >/dev/null 2>&1; then
		roots_override="$(cygpath -w "$roots_override")"
	fi

	log "reindexing scripts/release-smoke-fixture with the staged $target binary ($leg plugins)"
	output="$(cd "$project_dir" && G_MESH_HOME="$home_dir" G_MESH_PLUGIN_ROOTS_OVERRIDE="$roots_override" "$bin" reindex 2>&1)" && status=0 || status=$?
	echo "$output"
	[ "$status" -eq 0 ] || die "'$bin_name reindex' exited $status against the fixture - see output above"

	# A language with fixture files but no discovered plugin is reported, not
	# failed: reindex still exits 0. Every bundled language has a fixture file,
	# so this line means one of them was not discovered.
	if printf '%s\n' "$output" | grep -q 'has no plugin installed'; then
		die "'$bin_name reindex' reports a language with no plugin installed ($leg plugins) - its plugin was not discovered (see output above)"
	fi

	# g-mesh reindex prints "  index:   N nodes, M edges (X imports linked, Y
	# symbols linked)" - core/src/cli/reindex.rs's `render`, which has its own
	# unit tests, so a change to this format is a deliberate diff there, not
	# silent drift here.
	counts_line="$(printf '%s\n' "$output" | grep -E '^[[:space:]]*index:' || true)"
	[ -n "$counts_line" ] || die "reindex output has no 'index:' line - cannot verify node/edge counts (see output above)"

	nodes="$(printf '%s\n' "$counts_line" | grep -oE '[0-9]+ nodes' | grep -oE '[0-9]+')"
	edges="$(printf '%s\n' "$counts_line" | grep -oE '[0-9]+ edges' | grep -oE '[0-9]+')"
	[ -n "$nodes" ] && [ -n "$edges" ] || die "could not parse node/edge counts from: $counts_line"

	log "reindex reported $nodes node(s), $edges edge(s)"
	[ "$nodes" -gt 0 ] || die "0 nodes indexed - the staged binary did not extract anything from the fixture"
	[ "$edges" -gt 0 ] || die "0 edges indexed - the staged binary did not link anything in the fixture"

	# Best-effort per-language check - see this script's header. Non-fatal to
	# skip; fatal if it runs and finds a language with nothing to show for it.
	db="$(find "$home_dir/projects" -maxdepth 2 -name 'index.db' -print -quit 2>/dev/null || true)"
	if [ -n "$sqlite_via" ] && [ -n "$db" ]; then
		log "per-language check: querying $db (via $sqlite_via)"
		for ext in "${exts[@]}"; do
			count="$(sqlite_scalar "$db" "SELECT COUNT(*) FROM nodes WHERE filePath LIKE '%.$ext';")"
			# No `.$ext:` here: actions/setup-go's problem matcher (owner "go",
			# `^\s*(.+\.go):(?:(\d+):(\d+):)? (.*)`) reads `.go: ` as a compiler
			# error and annotates a passing job (GM-627).
			log "  [.$ext] $count node(s)"
			[ "$count" -gt 0 ] || die ".$ext contributed 0 nodes - that plugin ran but extracted nothing from its own fixture file (aggregate nodes=$nodes came entirely from the other languages)"
		done
	else
		log "per-language check skipped (neither sqlite3 nor a Python with its sqlite3 module on PATH, or no index.db found) - relying on the aggregate nodes/edges check above only"
	fi
	log "PASS ($leg): $target spawned its plugins, indexed the fixture, and produced a non-empty graph ($nodes nodes, $edges edges)"
}

# Every published language, and the ones the main archive carries.
langs=()
while IFS= read -r line; do
	if [ -n "$line" ]; then
		langs+=("$line")
	fi
done < <(bash "$SCRIPT_DIR/build-targets.sh" --plugins)
bundled_langs=()
while IFS= read -r line; do
	if [ -n "$line" ]; then
		bundled_langs+=("$line")
	fi
done < <(bash "$SCRIPT_DIR/build-targets.sh" --bundled)
[ ${#bundled_langs[@]} -gt 0 ] || die "build-targets.sh --bundled named no plugin"

# An optional plugin ships only as its own asset: the main archive's stage
# must not carry it.
for lang in "${langs[@]}"; do
	case " ${bundled_langs[*]} " in
	*" $lang "*) ;;
	*) [ ! -e "$stage_dir/plugins/$lang" ] || die "the stage carries plugins/$lang, but $lang is an optional plugin shipped only as its own asset" ;;
	esac
done

smoke_reindex "$stage_dir" bundled "${bundled_langs[@]}"

if [ -n "$asset_dir" ]; then
	# The per-plugin assets build-targets.sh names for this target: every odd
	# line after the main archive's pair, paired with --plugins by position.
	names=()
	while IFS= read -r line; do
		if [ -n "$line" ]; then
			names+=("$line")
		fi
	done < <(bash "$SCRIPT_DIR/build-targets.sh" --asset-names "$target")

	assets_stage="$work/assets-stage"
	log "plugin-asset leg: copying the stage and replacing plugins/ with the assets in $asset_dir"
	cp -R "$stage_dir" "$assets_stage"
	rm -rf "$assets_stage/plugins"
	mkdir -p "$assets_stage/plugins"
	i=0
	for lang in "${langs[@]}"; do
		asset="${names[$((2 + 2 * i))]}"
		i=$((i + 1))
		[ -f "$asset_dir/$asset" ] || die "plugin asset not found: $asset_dir/$asset"
		log "  unpacking $asset ($lang)"
		tar -xzf "$asset_dir/$asset" -C "$assets_stage/plugins" || die "could not unpack $asset"
	done

	smoke_reindex "$assets_stage" plugin-assets "${langs[@]}"
fi

log "PASS: $target's staged artifact spawned its plugins, indexed the fixture, and produced a non-empty graph"
