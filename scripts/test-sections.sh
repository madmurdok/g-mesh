#!/usr/bin/env bash
# The test suite as named sections, each a nextest filterset over the whole
# workspace. Why sections live here rather than in nextest profiles:
# docs/adr/0030-test-sections.md.
#
#   scripts/test-sections.sh list                    section names, in run order
#   scripts/test-sections.sh filter <section>        the section's filterset
#   scripts/test-sections.sh run [--profile P] [--keep-going] <section>...|all|full|none
#   scripts/test-sections.sh check                   check-ci, then: the sections partition the suite
#   scripts/test-sections.sh check-ci [<ci.yml>]     every section has its CI step, and no other
#
# `filter` and `run` also take the selectors `core-spawns-<plugin>` (plugin:
# a language of `build-targets.sh --plugins`): the core tests that start that plugin's real
# process, by module, as scripts/test-plugin-spawns.txt lists them.
#
# Invariants:
# - The sections partition the suite: every test, ignored ones included, is in
#   exactly one section. `check` proves it; CI runs it, and `cut-release.sh`
#   requires CI's step to have passed.
# - SECTIONS is the one section list. Each section has exactly one ci.yml step
#   named "tests: <section>" that runs it and whose `if:` selects it by name,
#   and every step that runs a section runs a listed one. `check-ci` proves it
#   without cargo; `check` runs it first.
# - `core-rest` is the complement of the other core lib sections, so a new
#   top-level core module lands in it without an edit here. It also holds
#   every test of `g-mesh-base`. The core lib sections select `g-mesh-index`
#   (the data-layer modules split out of core) as they select core's lib, so
#   its `graph` and `link` tests stay in `core-graph`. `core-rest` also holds
#   every test of `g-mesh-embed` (the embedding layer split out of core).
# - `core-mcp` holds every test of `g-mesh-mcp` (the MCP layer split out of
#   core).
# - `core-it` is the complement of `core-scripts` within core's `kind(test)`,
#   so a new core test binary lands in `core-it`, never in no section.
# - Every section runs with `--workspace` and selects by `package()`, never
#   `-p`: all sections share one build and one feature unification, and the
#   plugin and SDK binaries that core tests spawn always exist.
# - A section named in UNIX_ONLY_SECTIONS has only `cfg(unix)` tests, so on
#   Windows its binary is empty and `--no-tests=fail` would fail it. `run`
#   skips it there and says so; `--no-tests=fail` stays on for every other
#   section. `check` still lists it, so the partition does not depend on the
#   platform.
# - `core-spawns-<plugin>` selectors are not sections: they overlap core
#   sections, are not in `list`, and `check` does not see them.
#
# A section can be run by hand without this script:
#   cargo nextest run --workspace -E "$(scripts/test-sections.sh filter core-mcp)"
set -euo pipefail

CALLER_DIR="$PWD"
cd "$(dirname "$0")/.."

SECTIONS=(
	core-it
	core-scripts
	core-mcp
	core-daemon
	core-cli
	core-graph
	core-rest
	sdk
	sdk-lsp
	plugin-typescript
	plugin-rust
	plugin-python
	plugin-gdscript
	wire
)

# Sections whose every test is `cfg(unix)`: `run` skips them on Windows.
UNIX_ONLY_SECTIONS=(core-scripts)

SPAWN_MAP=scripts/test-plugin-spawns.txt

# Prints the modules of binary $2 (`it`, `scripts` or `lib`) whose row in
# SPAWN_MAP names plugin $1, joined with `|`. A row of another binary fails.
spawn_modules() {
	[ -r "$SPAWN_MAP" ] || {
		echo "test-sections: cannot read $SPAWN_MAP" >&2
		exit 2
	}
	awk -v p="$1" -v b="$2" -v map="$SPAWN_MAP" '
		{ sub(/\r$/, ""); sub(/#.*/, "") }
		NF == 0 { next }
		{
			i = index($1, ":")
			bin = substr($1, 1, i - 1)
			if (i == 0 || (bin != "it" && bin != "scripts" && bin != "lib")) {
				printf "test-sections: %s:%d: bad row \"%s\"\n", map, NR, $1 > "/dev/stderr"
				bad = 1
				exit 2
			}
			if (bin != b) next
			for (f = 2; f <= NF; f++) if ($f == p) { out = out (out == "" ? "" : "|") substr($1, i + 1); break }
		}
		END { if (!bad) print out }
	' "$SPAWN_MAP"
}

# Prints the filterset of the core tests that SPAWN_MAP says spawn plugin $1.
spawns_filter() {
	local mods clauses=""
	mods="$(spawn_modules "$1" it)" || exit 2
	[ -z "$mods" ] || clauses="(binary_id(g-mesh::it) & test(/^($mods)::/))"
	mods="$(spawn_modules "$1" scripts)" || exit 2
	[ -z "$mods" ] || clauses="${clauses:+$clauses | }(binary_id(g-mesh::scripts) & test(/^($mods)::/))"
	mods="$(spawn_modules "$1" lib)" || exit 2
	[ -z "$mods" ] || clauses="${clauses:+$clauses | }(kind(lib) & test(/^($mods)::/))"
	echo "package(g-mesh) & (${clauses:-none()})"
}

# Succeeds when $1 is a language of `build-targets.sh --plugins`.
bundled_plugin() {
	local plugins
	plugins="$(bash scripts/build-targets.sh --plugins)" || {
		echo "test-sections: could not read build-targets.sh --plugins" >&2
		exit 2
	}
	case $'\n'"$plugins"$'\n' in *$'\n'"$1"$'\n'*) return 0 ;; esac
	return 1
}

# Prints the filterset of section (or `core-spawns-<plugin>` selector) $1;
# returns 1 for an unknown name.
section_filter() {
	case "$1" in
	core-spawns-*)
		bundled_plugin "${1#core-spawns-}" || return 1
		spawns_filter "${1#core-spawns-}"
		;;
	core-it) echo 'package(g-mesh) & kind(test) & !binary_id(g-mesh::scripts)' ;;
	core-scripts) echo 'package(g-mesh) & binary_id(g-mesh::scripts)' ;;
	core-mcp) echo 'package(g-mesh-mcp)' ;;
	core-daemon) echo 'package(g-mesh) & kind(lib) & test(/^daemon::/)' ;;
	core-cli) echo 'package(g-mesh) & kind(lib) & test(/^cli::/)' ;;
	core-graph) echo '(package(g-mesh) | package(g-mesh-index)) & kind(lib) & test(/^(graph|link)::/)' ;;
	core-rest) echo '((package(g-mesh) | package(g-mesh-index)) & (kind(bin) | (kind(lib) & !test(/^(daemon|cli|graph|link)::/)))) | package(g-mesh-base) | package(g-mesh-embed)' ;;
	sdk) echo 'package(g-mesh-plugin-sdk)' ;;
	sdk-lsp) echo 'package(g-mesh-plugin-sdk-lsp)' ;;
	plugin-typescript) echo 'package(g-mesh-plugin-typescript)' ;;
	plugin-rust) echo 'package(g-mesh-plugin-rust)' ;;
	plugin-python) echo 'package(g-mesh-plugin-python)' ;;
	plugin-gdscript) echo 'package(g-mesh-plugin-gdscript)' ;;
	wire) echo 'package(g-mesh-wire) | package(g-mesh-walk) | package(g-mesh-manifest)' ;;
	*) return 1 ;;
	esac
}

usage() {
	cat >&2 <<'EOF'
usage: scripts/test-sections.sh list
       scripts/test-sections.sh filter <section>
       scripts/test-sections.sh run [--profile P] [--keep-going] <section>...|all|full|none
       scripts/test-sections.sh check
       scripts/test-sections.sh check-ci [<ci.yml>]
<section> may also be core-spawns-<plugin> (<plugin>: a language of build-targets.sh --plugins).
EOF
}

die_unknown() {
	echo "test-sections: unknown section '$1' (known: ${SECTIONS[*]}, core-spawns-<plugin>)" >&2
	exit 2
}

python_cmd() {
	# `python3` on the Unix images, `python` on windows-2022.
	command -v python3 || command -v python || {
		echo "test-sections: python3 is required" >&2
		exit 2
	}
}

# Succeeds when section $1 has tests on this host. `TEST_SECTIONS_UNAME`
# stands in for `uname -s` so the Windows answer can be tested on Unix.
section_runs_here() {
	local s
	case "${TEST_SECTIONS_UNAME:-$(uname -s)}" in
	MINGW* | MSYS* | CYGWIN*)
		for s in "${UNIX_ONLY_SECTIONS[@]}"; do
			[ "$s" != "$1" ] || return 1
		done
		;;
	esac
	return 0
}

require_nextest() {
	if ! cargo nextest --version >/dev/null 2>&1; then
		echo "test-sections: cargo-nextest is not installed (cargo install --locked cargo-nextest)" >&2
		exit 2
	fi
}

# Prints "<tests> <failures+errors>" from a JUnit file's root element, or "- -".
junit_counts() {
	local root tests failures errors
	root="$(grep -o -m1 '<testsuites[^>]*>' "$1" 2>/dev/null || true)"
	tests="$(sed -n 's/.* tests="\([0-9]*\)".*/\1/p' <<<"$root")"
	failures="$(sed -n 's/.* failures="\([0-9]*\)".*/\1/p' <<<"$root")"
	errors="$(sed -n 's/.* errors="\([0-9]*\)".*/\1/p' <<<"$root")"
	if [ -z "$tests" ]; then
		echo "- -"
	else
		echo "$tests $((${failures:-0} + ${errors:-0}))"
	fi
}

cmd_run() {
	local profile=default keep_going=0 saw_none=0
	local -a names=()
	while [ $# -gt 0 ]; do
		case "$1" in
		--profile)
			[ $# -ge 2 ] || {
				usage
				exit 2
			}
			profile="$2"
			shift 2
			;;
		--keep-going)
			keep_going=1
			shift
			;;
		# `full` and `none` are scripts/test-select.sh's answers.
		all | full)
			names+=("${SECTIONS[@]}")
			shift
			;;
		none)
			saw_none=1
			shift
			;;
		-*)
			usage
			exit 2
			;;
		*)
			names+=("$1")
			shift
			;;
		esac
	done
	if [ ${#names[@]} -eq 0 ] && [ "$saw_none" -eq 1 ]; then
		echo "== no sections selected"
		return 0
	fi
	[ ${#names[@]} -gt 0 ] || {
		usage
		exit 2
	}
	local name
	for name in "${names[@]}"; do
		section_filter "$name" >/dev/null || die_unknown "$name"
	done
	require_nextest
	# Before any build: only earlier builds' objects exist yet, so nothing
	# this run links can be pruned.
	scripts/prune-stale-objects.sh

	local junit_dir="${CARGO_TARGET_DIR:-target}/nextest/$profile"
	local failed=()
	if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
		printf '| section | result | seconds | tests | failed |\n| --- | --- | ---: | ---: | ---: |\n' >>"$GITHUB_STEP_SUMMARY"
	fi
	for name in "${names[@]}"; do
		local filter start status=0 secs result counts
		filter="$(section_filter "$name")"
		if ! section_runs_here "$name"; then
			echo "== $name: SKIP (unix-only section, no tests on this platform)"
			if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
				printf '| %s | SKIP | - | - | - |\n' "$name" >>"$GITHUB_STEP_SUMMARY"
			fi
			continue
		fi
		echo "== $name: $filter"
		# A stale JUnit file from an earlier invocation must not be taken for
		# this section's.
		rm -f "$junit_dir/junit.xml"
		start="$(date +%s)"
		cargo nextest run --workspace --features g-mesh/embed-eval --profile "$profile" --no-tests=fail -E "$filter" || status=$?
		secs=$(($(date +%s) - start))
		result=PASS
		[ "$status" -eq 0 ] || result=FAIL
		counts="- -"
		if [ -f "$junit_dir/junit.xml" ]; then
			mv "$junit_dir/junit.xml" "$junit_dir/junit-$name.xml"
			counts="$(junit_counts "$junit_dir/junit-$name.xml")"
		fi
		echo "== $name: $result in ${secs}s"
		if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
			# shellcheck disable=SC2086 # word-splits "<tests> <failed>" on purpose
			printf '| %s | %s | %s | %s | %s |\n' "$name" "$result" "$secs" $counts >>"$GITHUB_STEP_SUMMARY"
		fi
		if [ "$status" -ne 0 ]; then
			failed+=("$name")
			[ "$keep_going" -eq 1 ] || break
		fi
	done
	if [ ${#failed[@]} -gt 0 ]; then
		echo "== failed sections: ${failed[*]}" >&2
		return 1
	fi
}

# Checks workflow $1 against SECTIONS: each section has exactly one step that
# runs it (`run: scripts/test-sections.sh run --profile ci <section>`), named
# "tests: <section>", whose `if:` contains ' <section> '; no step runs a
# section SECTIONS lacks. Prints every disagreement and exits 1 on any.
cmd_check_ci() {
	local ci="$1"
	[ -r "$ci" ] || {
		echo "test-sections: cannot read $ci" >&2
		exit 2
	}
	local problems
	problems="$(awk -v sections="${SECTIONS[*]}" -v q="'" '
		BEGIN { n = split(sections, list, " "); for (i = 1; i <= n; i++) listed[list[i]] = 1 }
		function flush() {
			if (sec != "") runs[sec]++
			if (sec in listed) {
				if (name != "\"tests: " sec "\"") bad[++nbad] = "section " sec ": its step is named " name ", want \"tests: " sec "\""
				if (index(cond, q " " sec " " q) == 0) bad[++nbad] = "section " sec ": the if: of its step does not select it by name (" q " " sec " " q ")"
			}
			sec = ""; name = ""; cond = ""
		}
		{ sub(/\r$/, "") }
		/^[[:space:]]*- name:/ {
			flush()
			name = $0; sub(/^[[:space:]]*- name:[[:space:]]*/, "", name)
			next
		}
		/^[[:space:]]*if:/ { cond = $0; next }
		/^[[:space:]]*run: scripts\/test-sections\.sh run --profile ci [^[:space:]]+[[:space:]]*$/ {
			sec = $NF
			next
		}
		END {
			flush()
			for (i = 1; i <= n; i++) {
				if (runs[list[i]] != 1) bad[++nbad] = "section " list[i] ": " (runs[list[i]] + 0) " ci.yml steps run it, want exactly one"
			}
			for (s in runs) if (!(s in listed)) bad[++nbad] = "a ci.yml step runs " s ", which is not in SECTIONS"
			for (i = 1; i <= nbad; i++) print bad[i]
		}
	' "$ci")"
	if [ -n "$problems" ]; then
		echo "FAIL: $ci and the test sections disagree:" >&2
		printf '  %s\n' "${problems//$'\n'/$'\n'  }" >&2
		echo "A section is a SECTIONS entry in scripts/test-sections.sh plus one \"tests: <section>\" step in $ci." >&2
		return 1
	fi
	echo "OK: every section has exactly one CI step in $ci"
}

cmd_check() {
	cmd_check_ci .github/workflows/ci.yml
	require_nextest
	local py name
	py="$(python_cmd)"
	# Global, not local: the EXIT trap runs after this function returns.
	CHECK_DIR="$(mktemp -d)"
	trap 'rm -rf "$CHECK_DIR"' EXIT
	local dir="$CHECK_DIR"
	local -a args=("$dir/all.json")
	echo "== listing the whole suite"
	cargo nextest list --workspace --features g-mesh/embed-eval --run-ignored all --message-format json >"$dir/all.json"
	for name in "${SECTIONS[@]}"; do
		echo "== listing $name"
		cargo nextest list --workspace --features g-mesh/embed-eval --run-ignored all --message-format json \
			-E "$(section_filter "$name")" >"$dir/$name.json"
		args+=("$name=$dir/$name.json")
	done
	"$py" scripts/test-sections-check.py "${args[@]}"
}

case "${1:-}" in
list)
	printf '%s\n' "${SECTIONS[@]}"
	;;
filter)
	[ $# -eq 2 ] || {
		usage
		exit 2
	}
	section_filter "$2" || die_unknown "$2"
	;;
run)
	shift
	cmd_run "$@"
	;;
check)
	[ $# -eq 1 ] || {
		usage
		exit 2
	}
	cmd_check
	;;
check-ci)
	[ $# -le 2 ] || {
		usage
		exit 2
	}
	ci="${2:-.github/workflows/ci.yml}"
	case "$ci" in /*) ;; *) [ $# -eq 1 ] || ci="$CALLER_DIR/$ci" ;; esac
	cmd_check_ci "$ci"
	;;
*)
	usage
	exit 2
	;;
esac
