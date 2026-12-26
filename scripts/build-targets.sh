#!/usr/bin/env bash
#
# Builds `g-mesh` for one or more Rust target triples and packages each build
# into a release archive with a stable, predictable name.
#
# This script is the *single* implementation of "build -> stage -> archive ->
# checksum". CI (.github/workflows/release.yml) calls it instead of repeating
# the same tar/zip incantations in YAML, so the artifact names a release
# produces are the ones you can reproduce on your own machine by running this
# script - there is no second, subtly different code path that only exists
# inside a workflow file.
#
#   scripts/build-targets.sh                      # host target only
#   scripts/build-targets.sh x86_64-apple-darwin  # one explicit target
#   scripts/build-targets.sh --list               # the four supported triples
#   scripts/build-targets.sh --version            # version the artifacts are named after
#   scripts/build-targets.sh --plugins [cargo|go] # the published plugin languages,
#                                                 # all or of one build kind
#   scripts/build-targets.sh --bundled            # the plugin languages of the
#                                                 # main archive
#   scripts/build-targets.sh --asset-names [target...]
#                                                 # names a full release publishes
#   scripts/build-targets.sh --stage-dir <target>
#                                                 # the staging dir build_one()
#                                                 # left on disk for <target>
#
# The query flags answer questions *without building*, so they need
# neither cargo nor rustup and cost nothing to call. `--asset-names` exists for
# the publishing job in .github/workflows/release.yml: it uploads exactly the
# names this script says it emits, computed by the same code that emits them,
# so renaming an artifact here cannot silently desync the Release from the
# install script that fetches those names by URL. `--stage-dir` exists for
# scripts/release-smoke.sh (GM-333), for the same reason: the path it needs to
# run the staged binary from is computed here, once, rather than retyped.
#
# Environment:
#   G_MESH_VERSION  version string used in artifact names (default: the
#                   `version` field of core/Cargo.toml)
#   DIST_DIR        where archives land (default: <repo>/dist)
#   CARGO_PROFILE   cargo profile (default: release)
#   G_MESH_SKIP_PLUGIN_BUNDLE
#                   set to 1 to package the core binary alone - see below
#
# ---------------------------------------------------------------------------
# WHAT AN ARCHIVE CONTAINS
#
#   g-mesh[.exe]                     the core binary
#   plugins/typescript/              the JS/TS plugin: a cargo binary built
#                                    in the same workspace as core, for the
#                                    same target, and the plugin.toml core
#                                    discovers it through (built by
#                                    scripts/bundle-plugin.sh; see that
#                                    script's own header for GM-326). No
#                                    Node.js is needed to build or run it;
#                                    its semantic tier uses vtsls when one
#                                    is installed separately.
#   plugins/go/                     the Go plugin as one static, CGO-free
#                                    binary cross-compiled for this target,
#                                    with the plugin.toml core discovers it
#                                    through (scripts/bundle-go-plugin.sh)
#   plugins/rust/                    the Rust plugin: a cargo binary built in
#                                    the same workspace as core, for the same
#                                    target, and the plugin.toml core
#                                    discovers it through (built by
#                                    scripts/bundle-cargo-plugin.sh; see that
#                                    script's own header for GM-288)
#   plugins/python/                  the Python plugin: a cargo binary built
#                                    in the same workspace as core, for the
#                                    same target, and the plugin.toml core
#                                    discovers it through (built by
#                                    scripts/bundle-cargo-plugin.sh; see that
#                                    script's own header for GM-298). No
#                                    Python interpreter is required for the
#                                    structural tier this ships today - a
#                                    future semantic tier over pyright would
#                                    need one installed separately.
#   LICENSE, LICENSE-MIT, LICENSE-APACHE, README.md
#
# PLUGIN ASSETS
#
# Beside each main archive, one asset per language in PUBLISHED_PLUGINS:
#
#   g-mesh-plugin-<language>-v<version>-<target>.tar.gz   (.tar.gz on every
#                                                         target, Windows too)
#   g-mesh-plugin-<language>-v<version>-<target>.tar.gz.sha256
#
# Each one is the staged `plugins/<language>/` directory byte for byte, with
# `<language>/` as its only top-level entry (`plugin.toml` + the plugin
# binary), so unpacking it into a plugin root reproduces the bundled layout.
# A bundled plugin's asset is archived from the same stage as the main
# archive, never rebuilt, and scripts/prepare-release-assets.sh checks that its
# files are identical to `plugins/<language>/` inside the main archive of the
# same target. An optional plugin is staged into `<stage>.optional/plugins/`
# instead, ships only as its asset, and the main archive has no
# `plugins/<language>/`.
#
# The JS/TS plugin is not optional dressing: core cannot index a TypeScript
# project without one, so an archive missing it is not a release artifact.
# The Go, Rust and Python plugins ship for the same reason, one language
# later each. The Go plugin is the one that does cross-compile from any host
# (GOOS/GOARCH, CGO_ENABLED=0 - see scripts/bundle-go-plugin.sh); the other
# three are built on their target's own runner. Every part of
# an archive has to be for the *same* platform, which is why each target is
# built on its own runner (see .github/workflows/release.yml; since GM-613
# the one exception is x86_64 macOS, cross-built on the arm64 macOS runner,
# its architecture asserted with `lipo` and its smoke checks run under
# Rosetta - scripts/lib/runnable.sh) - the JS/TS,
# Rust and Python plugins are built the same way core itself is (`rustup
# target add` + `cargo build --target`, on that target's own runner) rather
# than through a second, plugin-specific cross-build path - see
# scripts/bundle-cargo-plugin.sh's own header for why that is deliberate.
#
# `G_MESH_SKIP_PLUGIN_BUNDLE=1` exists for the one case that is still useful
# without either plugin: exercising the Rust *core* cross-build path (macOS
# x86_64 -> aarch64 does work) when the resulting archive is known not to be
# shippable. It warns loudly, because that is exactly the state task 64
# shipped in and task 65 was opened to fix.
# ---------------------------------------------------------------------------

set -euo pipefail

# The platform set REQUIREMENTS.md implies. Kept here rather than only in the
# CI matrix so `--list` can state it in one authoritative place.
SUPPORTED_TARGETS=(
	x86_64-apple-darwin
	aarch64-apple-darwin
	x86_64-unknown-linux-gnu
	x86_64-pc-windows-msvc
)

# Every language whose plugin is published as its own plugin asset, as
# <language>:<kind>:<delivery>. The kind is how the plugin is built: `cargo` is
# a cargo workspace crate under plugins/<language> with its own version, `go` a
# Go module. The delivery is `bundled` for a plugin the main archive carries
# and `optional` for one a person adds with `g-mesh plugins install
# <language>`. This is the one plugin list, read in two meanings:
#   --plugins [kind]  every published plugin (PUBLISHED_PLUGINS). It must name
#                     the same languages as core's `languages::CATALOGUE`, so
#                     that every `install_command()` core prints has an asset
#                     behind it, and `--asset-names` iterates it.
#   --bundled         the plugins of the main archive (BUNDLED_PLUGINS).
PLUGINS=(
	typescript:cargo:bundled
	go:go:bundled
	rust:cargo:bundled
	python:cargo:bundled
	gdscript:cargo:optional
)
PUBLISHED_PLUGINS=("${PLUGINS[@]%%:*}")
BUNDLED_PLUGINS=()
for _entry in "${PLUGINS[@]}"; do
	case "${_entry##*:}" in
	bundled) BUNDLED_PLUGINS+=("${_entry%%:*}") ;;
	optional) ;;
	*) echo "build-targets: PLUGINS entry '$_entry' has no delivery (bundled or optional)" >&2 && exit 1 ;;
	esac
done
unset _entry

# Prints the languages of PLUGINS whose kind is $1, or all of them for no $1.
plugins_of_kind() {
	local entry kind
	case "${1:-}" in "" | cargo | go) ;; *) die "unknown plugin kind '$1' (try cargo, go)" ;; esac
	for entry in "${PLUGINS[@]}"; do
		kind="${entry#*:}"
		kind="${kind%%:*}"
		[ -z "${1:-}" ] || [ "$kind" = "$1" ] || continue
		printf '%s\n' "${entry%%:*}"
	done
}

# Succeeds when language $1 is in BUNDLED_PLUGINS.
is_bundled() {
	local lang
	for lang in "${BUNDLED_PLUGINS[@]}"; do
		[ "$lang" != "$1" ] || return 0
	done
	return 1
}

# The stage optional plugins are bundled into, beside the main stage $1.
optional_stage_for() {
	printf '%s.optional\n' "$1"
}

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=scripts/lib/runnable.sh
. "$REPO_ROOT/scripts/lib/runnable.sh"
DIST_DIR="${DIST_DIR:-$REPO_ROOT/dist}"
CARGO_PROFILE="${CARGO_PROFILE:-release}"

die() {
	echo "build-targets: $*" >&2
	exit 1
}

log() {
	echo "==> $*"
}

host_triple() {
	rustc -vV | awk '/^host: / { print $2 }'
}

# The `version` of the [package] section of core/Cargo.toml. Restricted to that
# section on purpose: `version = ` also appears under [dependencies].
crate_version() {
	awk '
		/^\[/ { in_package = ($0 == "[package]") }
		in_package && /^version[[:space:]]*=/ {
			gsub(/[",]/, "", $3); print $3; exit
		}
	' "$REPO_ROOT/core/Cargo.toml"
}

resolve_version() {
	local version="${G_MESH_VERSION:-$(crate_version)}"
	[ -n "$version" ] || die "could not determine version from core/Cargo.toml"
	printf '%s\n' "$version"
}

sha256_of() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1"
	elif command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$1"
	else
		die "no sha256sum/shasum available to checksum $1"
	fi
}

# Windows gets a .zip (what someone downloading a Windows build expects, and
# what every other Rust CLI ships); everything else gets a .tar.gz.
archive_ext_for() {
	case "$1" in
	*-windows-*) echo "zip" ;;
	*) echo "tar.gz" ;;
	esac
}

# The two names every artifact is derived from, in one place. `build_one` and
# `--asset-names` both go through these, which is what makes "the names CI
# publishes" and "the names this script writes" the same string by
# construction rather than by two developers keeping two spellings in step.
artifact_stem_for() {
	echo "g-mesh-v$2-$1" # $1 = target, $2 = version
}

archive_name_for() {
	echo "$(artifact_stem_for "$1" "$2").$(archive_ext_for "$1")"
}

# $1 = target, $2 = version, $3 = language. Always .tar.gz, whatever the target.
plugin_asset_name_for() {
	echo "g-mesh-plugin-$3-v$2-$1.tar.gz"
}

# The script under scripts/ that stages one language's plugin.
bundle_script_for() {
	case "$1" in
	typescript) echo "bundle-plugin.sh" ;;
	go) echo "bundle-go-plugin.sh" ;;
	rust | python | gdscript) echo "bundle-cargo-plugin.sh" ;;
	*) die "no bundle script for plugin language '$1'" ;;
	esac
}

# Writes the plugin asset $2 for language $3 from $1/plugins/$3 (the stage)
# into $DIST_DIR, plus its .sha256 in the same format as the main archive's.
# COPYFILE_DISABLE keeps macOS tar from adding AppleDouble `._*` entries, which
# would break the asset's "exactly plugin.toml + binary" layout.
make_plugin_asset() {
	local stage_dir="$1" asset_name="$2" lang="$3"
	local plugins_dir="$stage_dir/plugins"
	[ -f "$plugins_dir/$lang/plugin.toml" ] || die "no staged plugin.toml for $lang in $plugins_dir/$lang"
	rm -f "$DIST_DIR/$asset_name" "$DIST_DIR/$asset_name.sha256"
	COPYFILE_DISABLE=1 tar -czf "$DIST_DIR/$asset_name" -C "$plugins_dir" "$lang"
	[ -f "$DIST_DIR/$asset_name" ] || die "plugin asset was not created: $DIST_DIR/$asset_name"
	(cd "$DIST_DIR" && sha256_of "$asset_name" >"$asset_name.sha256")
}

# Creates $2 (an archive) from the directory $1, which must live inside
# $DIST_DIR. Both branches store the staging directory itself as the single
# top-level entry, so unpacking never scatters files into the current
# directory.
make_archive() {
	local stage_dir="$1" archive_path="$2"
	local parent base
	parent="$(dirname "$stage_dir")"
	base="$(basename "$stage_dir")"

	case "$archive_path" in
	*.zip)
		# GitHub's windows runners ship 7-Zip; Git Bash's GNU tar cannot write
		# zip files, so PowerShell is the fallback rather than `tar -a`.
		if command -v 7z >/dev/null 2>&1; then
			(cd "$parent" && 7z a -tzip -bso0 -bsp0 "$(basename "$archive_path")" "$base")
		elif command -v powershell.exe >/dev/null 2>&1; then
			# PowerShell cannot read Git Bash's `/c/...` style paths, so hand it
			# native Windows ones.
			local win_stage="$stage_dir" win_archive="$archive_path"
			if command -v cygpath >/dev/null 2>&1; then
				win_stage="$(cygpath -w "$stage_dir")"
				win_archive="$(cygpath -w "$archive_path")"
			fi
			powershell.exe -NoProfile -NonInteractive -Command \
				"Compress-Archive -Path '$win_stage' -DestinationPath '$win_archive' -Force"
		else
			die "cannot create $archive_path: neither 7z nor powershell.exe found"
		fi
		;;
	*)
		tar -czf "$archive_path" -C "$parent" "$base"
		;;
	esac
}

build_one() {
	local target="$1" version="$2" host="$3"
	local bin_name="g-mesh" stage_dir archive_path

	case "$target" in
	*-windows-*) bin_name="g-mesh.exe" ;;
	esac

	log "installing rust std for $target (no-op if already present)"
	rustup target add "$target" >/dev/null

	log "building g-mesh $version for $target (profile: $CARGO_PROFILE)"
	(cd "$REPO_ROOT/core" && cargo build --profile "$CARGO_PROFILE" --target "$target")

	# Cargo names the output directory after the profile, with one exception:
	# the `dev` profile builds into `debug/`.
	local profile_dir="$CARGO_PROFILE"
	if [ "$profile_dir" = "dev" ]; then
		profile_dir="debug"
	fi

	# `$REPO_ROOT/target`, not `$REPO_ROOT/core/target`: GM-284 made the
	# repository root the cargo workspace root (see the root Cargo.toml), and
	# cargo puts the build directory there, whichever member's manifest the
	# build was invoked through.
	local built="$REPO_ROOT/target/$target/$profile_dir/$bin_name"
	[ -f "$built" ] || die "expected binary not found: $built"

	stage_dir="$DIST_DIR/$(artifact_stem_for "$target" "$version")"
	rm -rf "$stage_dir"
	mkdir -p "$stage_dir"
	cp "$built" "$stage_dir/$bin_name"
	# GM-613: on a macOS target, the staged binary must be exactly that
	# target's architecture - the x86_64 one is cross-built on arm64 and run
	# under Rosetta, which would also run a mislabelled arm64 binary.
	assert_macho_arch "$stage_dir/$bin_name" "$target"
	# License texts must travel with the binary (MIT OR Apache-2.0 both require
	# the notice be distributed); the README explains `g-mesh model fetch`,
	# which a downloaded binary needs before `search_code` works.
	cp "$REPO_ROOT/LICENSE" "$REPO_ROOT/LICENSE-MIT" "$REPO_ROOT/LICENSE-APACHE" \
		"$REPO_ROOT/README.md" "$stage_dir/"

	# `plugins/` beside the binary is not a convention this script invents - it
	# is where `plugin_manifest::bundled_roots` looks in an installed layout,
	# which is what makes the unpacked archive work from any directory.
	if [ "${G_MESH_SKIP_PLUGIN_BUNDLE:-}" = "1" ]; then
		echo "build-targets: WARNING: G_MESH_SKIP_PLUGIN_BUNDLE=1 - packaging $target with no plugins. The resulting archive CANNOT index anything and must not be published." >&2
	else
		# Optional plugins are staged into a sibling stage that only
		# make_plugin_asset reads, so the main archive never carries them.
		local lang bundle_script lang_stage optional_stage
		optional_stage="$(optional_stage_for "$stage_dir")"
		rm -rf "$optional_stage"
		for lang in "${PUBLISHED_PLUGINS[@]}"; do
			lang_stage="$stage_dir"
			is_bundled "$lang" || lang_stage="$optional_stage"
			log "bundling the $lang plugin for $target"
			bundle_script="$(bundle_script_for "$lang")"
			# bundle-cargo-plugin.sh serves several languages and takes the language first.
			local lang_arg=()
			[ "$bundle_script" != bundle-cargo-plugin.sh ] || lang_arg=("$lang")
			CARGO_PROFILE="$CARGO_PROFILE" bash "$REPO_ROOT/scripts/$bundle_script" ${lang_arg[@]+"${lang_arg[@]}"} "$target" "$lang_stage/plugins"
		done
		# From the stage just bundled and before the main archive, so a
		# bundled plugin's asset and its copy in the main archive carry the
		# same bytes.
		for lang in "${PUBLISHED_PLUGINS[@]}"; do
			lang_stage="$stage_dir"
			is_bundled "$lang" || lang_stage="$optional_stage"
			log "plugin asset: $(plugin_asset_name_for "$target" "$version" "$lang")"
			make_plugin_asset "$lang_stage" "$(plugin_asset_name_for "$target" "$version" "$lang")" "$lang"
		done
	fi

	archive_path="$DIST_DIR/$(archive_name_for "$target" "$version")"
	rm -f "$archive_path"
	make_archive "$stage_dir" "$archive_path"
	[ -f "$archive_path" ] || die "archive was not created: $archive_path"

	(cd "$DIST_DIR" && sha256_of "$(basename "$archive_path")" >"$(basename "$archive_path").sha256")

	# Only meaningful where the staged binary can be executed: natively, or
	# (GM-613) x86_64 macOS under Rosetta on an arm64 Mac - see
	# scripts/lib/runnable.sh. Elsewhere it is skipped, and with
	# G_MESH_REQUIRE_SMOKE=1 (release.yml) a skip fails the build rather than
	# looking like it passed.
	if can_run_target "$target" "$host"; then
		log "smoke test: $bin_name --version"
		local reported
		reported="$("$stage_dir/$bin_name" --version)"
		echo "$reported"
		# The binary's version comes from CARGO_PKG_VERSION (clap's bare
		# `version` in cli/mod.rs), so it must agree with the version in the
		# archive's name. When it does not, something stale got packaged - the
		# exact failure that is invisible until a user reports it.
		case "$reported" in
		*"$version"*) ;;
		*) die "version mismatch: archive says $version, binary says '$reported'" ;;
		esac

		# The check task 64 could not make: that the *staged* binary finds the
		# *staged* plugins, through the same discovery an unpacked archive uses
		# (`plugins/` beside the executable). This is the one that fails if the
		# path resolution regresses back to a compile-time path. All bundled
		# plugins are required, not just one - GM-288 added the Rust check
		# alongside the JS/TS one that was already here, and GM-298 adds the
		# Python one the same way. `plugins list` reads manifests only, so
		# since GM-326 the JS/TS check also requires the cargo-built plugin
		# binary the staged manifest spawns: a manifest with no binary beside
		# it is discovered but cannot index anything. The pattern wants a
		# loaded manifest (`<language>  <version>  ...`), not an error line, and
		# anchors every language to the line start: each line also carries a
		# `dir=` path, which may contain a language's name.
		if [ "${G_MESH_SKIP_PLUGIN_BUNDLE:-}" != "1" ]; then
			log "smoke test: the staged binary discovers the staged plugins"
			local plugins_output ts_exe="g-mesh-plugin-typescript"
			case "$target" in
			*-windows-*) ts_exe="g-mesh-plugin-typescript.exe" ;;
			esac
			plugins_output="$("$stage_dir/$bin_name" plugins list)"
			{ echo "$plugins_output" | grep -Eq "^typescript +[0-9]" &&
				[ -f "$stage_dir/plugins/typescript/$ts_exe" ]; } ||
				die "the staged binary does not discover the typescript plugin staged beside it, or its binary plugins/typescript/$ts_exe is missing"
			echo "$plugins_output" | grep -Eq "^go +[0-9]" ||
				die "the staged binary does not discover the go plugin staged beside it"
			echo "$plugins_output" | grep -Eq "^rust +[0-9]" ||
				die "the staged binary does not discover the rust plugin staged beside it"
			echo "$plugins_output" | grep -Eq "^python +[0-9]" ||
				die "the staged binary does not discover the python plugin staged beside it"
		fi
	else
		smoke_skip_or_die "the staged binary's --version and plugins list checks" "$target" "$host"
	fi

	log "artifact: $archive_path"
}

main() {
	# The query flags deliberately return before the toolchain checks below:
	# CI's publishing job asks this script for names on a runner that has no
	# Rust installed, and installing one just to print a string would be absurd.
	case "${1:-}" in
	--list)
		printf '%s\n' "${SUPPORTED_TARGETS[@]}"
		return 0
		;;
	--version)
		resolve_version
		return 0
		;;
	--plugins)
		plugins_of_kind "${2:-}"
		return 0
		;;
	--bundled)
		printf '%s\n' "${BUNDLED_PLUGINS[@]}"
		return 0
		;;
	--asset-names)
		shift
		local asset_version asset_targets=("$@") asset_target archive asset_lang plugin_asset
		asset_version="$(resolve_version)"
		if [ ${#asset_targets[@]} -eq 0 ]; then
			asset_targets=("${SUPPORTED_TARGETS[@]}")
		fi
		for asset_target in "${asset_targets[@]}"; do
			archive="$(archive_name_for "$asset_target" "$asset_version")"
			# Per target: the main archive and its checksum on the first two
			# lines (consumers index them positionally), then one asset/checksum
			# pair per plugin in PUBLISHED_PLUGINS order. Every asset is on an odd
			# line, its .sha256 on the even line after it.
			printf '%s\n%s\n' "$archive" "$archive.sha256"
			for asset_lang in "${PUBLISHED_PLUGINS[@]}"; do
				plugin_asset="$(plugin_asset_name_for "$asset_target" "$asset_version" "$asset_lang")"
				printf '%s\n%s\n' "$plugin_asset" "$plugin_asset.sha256"
			done
		done
		return 0
		;;
	--stage-dir)
		# GM-333: scripts/release-smoke.sh needs the exact same staging
		# directory build_one() just wrote to, without a caller having to
		# retype `artifact_stem_for`'s formula - the "generated, not typed"
		# rule .github/workflows/release.yml's header already states for
		# asset names applies here too.
		shift
		local sd_target="${1:-}"
		[ -n "$sd_target" ] || die "--stage-dir requires a target argument"
		printf '%s\n' "$DIST_DIR/$(artifact_stem_for "$sd_target" "$(resolve_version)")"
		return 0
		;;
	-*)
		die "unknown flag: $1 (try --list, --version, --plugins, --bundled, --asset-names, --stage-dir)"
		;;
	esac

	command -v rustup >/dev/null 2>&1 || die "rustup is required"
	command -v cargo >/dev/null 2>&1 || die "cargo is required"

	local host version
	host="$(host_triple)"
	version="$(resolve_version)"

	local targets=("$@")
	if [ ${#targets[@]} -eq 0 ]; then
		targets=("$host")
	fi

	mkdir -p "$DIST_DIR"
	log "version=$version host=$host dist=$DIST_DIR"

	local target
	for target in "${targets[@]}"; do
		build_one "$target" "$version" "$host"
	done

	log "done: ${#targets[@]} target(s)"
}

main "$@"
