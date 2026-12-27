#!/usr/bin/env bash
# Maps a set of changed paths to the test sections of scripts/test-sections.sh
# that the change can affect. The rule and why: docs/adr/0030-test-sections.md
# (and the rule table in docs/design/GM-540-GM-539-test-sections.md, section 6).
#
#   scripts/test-select.sh [--narrow] [--base <ref>]       paths changed since <ref>
#   scripts/test-select.sh [--narrow] --paths-from <file>  paths listed in <file>, one per line
#
# `--narrow` (scripts/test-local.sh only, never CI) narrows the leaf-module
# and plugin rows below; CI calls without it and keeps every core section for
# any core or plugin change.
#
# Prints exactly one line: `full`, `none`, or section names in run order,
# space-separated, then any `core-spawns-<plugin>` selectors. The output is
# valid arguments for `scripts/test-sections.sh run`. With `--go` it prints `1` if the diff needs
# the Go plugin's own tests (plugins/go/), `0` otherwise.
#
# With git, the changed paths are `git diff <base>...HEAD` plus uncommitted and
# untracked files. The default base is the merge-base with the nearest
# `release-*` branch, local or on origin.
#
# Invariants:
# - A path no rule names selects `full`: an unknown path is never skipped.
# - A change to anything every crate builds on (wire, the manifest schema,
#   the SDK, cargo and nextest config, CI and this selection machinery)
#   selects `full`.
# - A change under `core-base/` selects every core section, in both modes:
#   its lib tests run in `core-rest`, and every core module builds on it.
# - A change under `core/` selects every core section; one under
#   `core/tests/log_line/` (which the SDK's tests include) adds `sdk`. With
#   `--narrow` only: `core/src/cli/` or `core-mcp/src/` selects that module's
#   lib section and `core-it` (`cli/` also `core-rest`: a storage test calls
#   `cli::status::index_status`); `core/tests/it/` selects `core-it`;
#   `core/tests/scripts/` selects `core-it` and `core-scripts`; any other
#   `core/src/` path outside SCRIPTS_CLOSURE selects every core section but
#   `core-scripts`.
# - `core-index/` (the data-layer modules split out of core) is selected as
#   `core/src/` is: every core section, and with `--narrow` a `core-index/src/`
#   path outside SCRIPTS_CLOSURE selects every core section but
#   `core-scripts`. Its lib tests run in `core-graph` and `core-rest`.
# - `core-embed/` (the embedding layer split out of core) is selected as
#   `core-index/` is. Its lib tests run in `core-rest`.
# - `core-mcp/` (the MCP layer split out of core) is selected as `core/` is:
#   every core section; with `--narrow` a `core-mcp/src/` path selects as
#   above. Its lib tests run in `core-mcp`.
# - SCRIPTS_CLOSURE holds every core source file the `g-mesh::scripts` tests
#   reach (through `testkit.rs`, they use only `plugin_manifest::read_manifest`
#   and `languages::CATALOGUE`); a new core use in core/tests/scripts extends it.
# - A change under `scripts/` selects `core-scripts`, in both modes: those
#   tests read scripts/.
# - A plugin change selects that plugin's section and every core section, never
#   another plugin's section. With `--narrow` only, a change under
#   plugins/<p>/ other than its plugin.toml or Cargo.toml (which core tests
#   read) selects `plugin-<p>` and `core-spawns-<p>` instead of every core
#   section: the core tests scripts/test-plugin-spawns.txt says start <p>.
#   A plugin here is one with a `plugin-<p>` section in SECTIONS; a path
#   under any other plugins/<p>/ (go and sdk-lsp aside) selects `full`.
# - A change under plugins/sdk-lsp/ selects `sdk-lsp`, every `plugin-<p>`
#   section and every core section. With `--narrow`, other than its
#   Cargo.toml, `sdk-lsp`, every `plugin-<p>` and its `core-spawns-<p>`.
# - A `core-spawns-<p>` selector is printed only while some core section that
#   holds a test binary of scripts/test-plugin-spawns.txt is missing from the
#   selection; it is a subset of the core sections.
set -euo pipefail

cd "$(dirname "$0")/.."

usage() {
	cat >&2 <<'EOF'
usage: scripts/test-select.sh [--narrow] [--base <ref>]
       scripts/test-select.sh --go [--base <ref> | --paths-from <file>]
       scripts/test-select.sh [--narrow] --paths-from <file>
EOF
}

die() {
	echo "test-select: $*" >&2
	exit 2
}

base=""
paths_from=""
narrow=""
go_query=""
while [ $# -gt 0 ]; do
	case "$1" in
	--narrow)
		narrow=1
		shift
		;;
	--go)
		go_query=1
		shift
		;;
	--base)
		[ $# -ge 2 ] || {
			usage
			exit 2
		}
		base="$2"
		shift 2
		;;
	--paths-from)
		[ $# -ge 2 ] || {
			usage
			exit 2
		}
		paths_from="$2"
		shift 2
		;;
	*)
		usage
		exit 2
		;;
	esac
done
[ -z "$base" ] || [ -z "$paths_from" ] || die "--base and --paths-from are exclusive"

# The `release-*` ref, local or on origin, whose merge-base with HEAD is the
# fewest commits behind HEAD.
nearest_release_base() {
	local ref mb n best="" best_n=""
	while IFS= read -r ref; do
		mb="$(git merge-base HEAD "$ref" 2>/dev/null)" || continue
		n="$(git rev-list --count "$mb..HEAD")"
		if [ -z "$best_n" ] || [ "$n" -lt "$best_n" ]; then
			best="$ref"
			best_n="$n"
		fi
	done < <(git for-each-ref --format='%(refname:short)' 'refs/heads/release-*' 'refs/remotes/origin/release-*')
	[ -n "$best" ] || return 1
	echo "$best"
}

changed_paths() {
	if [ -n "$paths_from" ]; then
		[ -r "$paths_from" ] || die "cannot read $paths_from"
		cat "$paths_from"
		return
	fi
	if [ -z "$base" ]; then
		base="$(nearest_release_base)" || die "no release-* branch shares history with HEAD; pass --base <ref>"
		echo "test-select: base $base" >&2
	fi
	git rev-parse --verify --quiet "$base^{commit}" >/dev/null || die "unknown base '$base'"
	# --no-renames: a move out of wire/ must report the wire/ path too.
	git diff --name-only --no-renames "$base...HEAD" || die "git diff $base...HEAD failed"
	git diff --name-only --no-renames HEAD || die "git diff HEAD failed"
	git ls-files --others --exclude-standard || die "git ls-files failed"
}

# Section names come from test-sections.sh, so the two scripts cannot disagree.
# Unquoted on purpose: one name per word.
# shellcheck disable=SC2207
SECTIONS=($(scripts/test-sections.sh list))
[ ${#SECTIONS[@]} -gt 0 ] || die "scripts/test-sections.sh list printed nothing"
CORE=()
CORE_LIB=()
PLUGIN_SECTIONS=()
for s in "${SECTIONS[@]}"; do
	case "$s" in core-*) CORE+=("$s") ;; esac
	case "$s" in core-it | core-scripts) ;; core-*) CORE_LIB+=("$s") ;; esac
	case "$s" in plugin-*) PLUGIN_SECTIONS+=("$s") ;; esac
done

full=0
go=0
selected=" "
add() {
	local s
	for s in "$@"; do
		case "$selected" in *" $s "*) ;; *) selected="$selected$s " ;; esac
	done
}

# One path, first matching row wins. Sets `full` or adds sections.
classify() {
	case "$1" in
	wire/* | manifest/* | plugins/sdk/*) full=1 ;;
	Cargo.toml | Cargo.lock | .cargo/* | .config/nextest.toml | rust-toolchain*) full=1 ;;
	.github/workflows/* | scripts/test-sections.sh | scripts/test-sections-check.py | scripts/test-select.sh) full=1 ;;
	scripts/test-plugin-spawns.txt) full=1 ;;
	scripts/test-local.sh | scripts/test-heavy-report.py) full=1 ;;
	.gitattributes) full=1 ;;
	core/tests/log_line/*) add sdk "${CORE[@]}" ;;
	core-base/*) add "${CORE[@]}" ;;
	# Leaf modules, local runs only: their lib tests and the integration tests,
	# not the rest of the lib (docs/adr/0031-local-test-runs.md).
	core/src/cli/*) if [ -n "$narrow" ]; then add core-cli core-rest core-it; else add "${CORE[@]}"; fi ;;
	core-mcp/src/*) if [ -n "$narrow" ]; then add core-mcp core-it; else add "${CORE[@]}"; fi ;;
	core-mcp/*) add "${CORE[@]}" ;;
	# SCRIPTS_CLOSURE
	core/src/lib.rs | core/src/testkit.rs | core-index/src/lib.rs | core/src/log.rs | core-index/src/languages.rs | core-index/src/languages/* | \
		core-index/src/plugin_manifest.rs | core-index/src/plugin_manifest/* | core/src/project_walk.rs | \
		core-index/src/storage/language_outcome.rs | \
		core-index/src/link/symbol_links.rs | core-index/src/link/symbol_links/* | core/src/protocol/*)
		add "${CORE[@]}"
		;;
	core/src/* | core-index/src/* | core-embed/src/*) if [ -n "$narrow" ]; then add core-it "${CORE_LIB[@]}"; else add "${CORE[@]}"; fi ;;
	core-index/* | core-embed/*) add "${CORE[@]}" ;;
	core/tests/it/*) if [ -n "$narrow" ]; then add core-it; else add "${CORE[@]}"; fi ;;
	core/tests/scripts/*) if [ -n "$narrow" ]; then add core-it core-scripts; else add "${CORE[@]}"; fi ;;
	core/*) add "${CORE[@]}" ;;
	plugins/sdk-lsp/*)
		case "$narrow:$1" in
		1:plugins/sdk-lsp/Cargo.toml | :*) add sdk-lsp "${PLUGIN_SECTIONS[@]}" "${CORE[@]}" ;;
		*)
			local s
			add sdk-lsp "${PLUGIN_SECTIONS[@]}"
			for s in "${PLUGIN_SECTIONS[@]}"; do add "core-spawns-${s#plugin-}"; done
			;;
		esac
		;;
	plugins/go/*)
		go=1
		case "$narrow:$1" in
		1:plugins/go/plugin.toml | :*) add "${CORE[@]}" ;;
		*) add core-spawns-go ;;
		esac
		;;
	plugins/*/*)
		local plugin="${1#plugins/}"
		plugin="${plugin%%/*}"
		case " ${PLUGIN_SECTIONS[*]} " in
		*" plugin-$plugin "*)
			case "$narrow:$1" in
			1:plugins/*/plugin.toml | 1:plugins/*/Cargo.toml | :*) add "plugin-$plugin" "${CORE[@]}" ;;
			*) add "plugin-$plugin" "core-spawns-$plugin" ;;
			esac
			;;
		*) full=1 ;;
		esac
		;;
	README.md) add core-cli ;;
	scripts/*) add core-it core-scripts core-cli ;;
	eval/*) add core-cli ;;
	docs/* | *.md | LICENSE* | .gitignore | .git-blame-ignore-revs | clippy.toml | rustfmt.toml) ;;
	*) full=1 ;;
	esac
}

# A command substitution, not a process substitution: a failing `die` in
# changed_paths must stop this script, never read as "no paths changed".
paths="$(changed_paths)"
while IFS= read -r path; do
	# Tolerates CRLF lists and blank lines.
	path="${path%$'\r'}"
	[ -n "$path" ] || continue
	classify "$path"
	[ "$full" -eq 0 ] || break
done <<<"$paths"

if [ -n "$go_query" ]; then
	# `--go`: does the diff need the Go plugin's own tests (plugins/go/)? A
	# full selection always does. Prints 1 or 0.
	if [ "$full" -eq 1 ] || [ "$go" -eq 1 ]; then echo 1; else echo 0; fi
elif [ "$full" -eq 1 ]; then
	echo full
elif [ "$selected" = " " ]; then
	echo none
else
	out=()
	for s in "${SECTIONS[@]}"; do
		case "$selected" in *" $s "*) out+=("$s") ;; esac
	done
	map_has_scripts=0
	if grep -q '^scripts:' scripts/test-plugin-spawns.txt 2>/dev/null; then map_has_scripts=1; fi
	spawns_covered=1
	for s in "${CORE[@]}"; do
		[ "$s" != core-scripts ] || [ "$map_has_scripts" -eq 1 ] || continue
		case "$selected" in *" $s "*) ;; *) spawns_covered=0 ;; esac
	done
	if [ "$spawns_covered" -eq 0 ]; then
		# Cargo plugins, then go ones: the order the selectors are printed in.
		spawn_plugins="$(bash scripts/build-targets.sh --plugins cargo && bash scripts/build-targets.sh --plugins go)" ||
			die "could not read build-targets.sh --plugins"
		for p in $spawn_plugins; do
			s="core-spawns-$p"
			case "$selected" in *" $s "*) out+=("$s") ;; esac
		done
	fi
	echo "${out[*]}"
fi
