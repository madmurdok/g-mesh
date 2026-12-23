#!/usr/bin/env bash
# Core build baseline (GM-744): cold `cargo build -p g-mesh --lib --timings`, then
# incremental rebuilds after touching three module roots, REPEATS times each.
#
#   docs/results/GM-744/measure-core-build.sh [--dry-run] [--tiny] [--probe-only] [repo-root]
#
# --dry-run  print the commands, run nothing
# --probe-only  skip the cold build and the touch rows; run only the content-changing
#            variant on the existing warm target (a warm-up build runs first, unrecorded)
# --no-cold  skip the rm -rf and the cold row; one unrecorded warm-up build, then the rows
# --tiny     smoke test: the toolchain assert plus one touch+build of the tiny `wire` crate
# Each probe row appends `#[allow(dead_code)] const GM744_PROBE: u32 = <repeat>;` to the file
# (different value per repeat), builds, and `git checkout -- <file>` restores it; an exit trap
# restores the files so an interrupted run leaves no edit.
# Env: EXTRA_FILE (optional, space-separated repo-relative paths added as further touch/probe rows),
#      COOLDOWN (seconds slept before each recorded build, default 0),
#      LOAD_MAX (default empty = off; after COOLDOWN wait until the 1-minute load is below it, max 20 min),
#      REPEATS (default 3), OUT (default <repo>/docs/results/GM-744/run-<date>).
# Invariants: toolchain is 1.97.1 (the CI pin); sccache is off (a cache hit measures
# nothing); the target dir is $TARGET (outside the repo), removed before the cold build.
set -euo pipefail

DRY=0; TINY=0; PROBE_ONLY=0; NO_COLD=0; ROOT=""
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    --tiny) TINY=1 ;;
    --probe-only) PROBE_ONLY=1 ;;
    --no-cold) NO_COLD=1 ;;
    *) ROOT="$a" ;;
  esac
done
ROOT="${ROOT:-$(cd "$(dirname "$0")/../../.." && pwd)}"
REPEATS="${REPEATS:-3}"
COOLDOWN="${COOLDOWN:-0}"
OUT="${OUT:-$ROOT/docs/results/GM-744/run-$(date +%Y%m%d-%H%M%S)}"
export PATH="$HOME/.cargo/bin:$PATH" RUSTUP_TOOLCHAIN=1.97.1
export RUSTC_WRAPPER="" CARGO_BUILD_RUSTC_WRAPPER=""
export CARGO_TARGET_DIR="${TARGET:-/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-744/target-measure}"
TOUCHES=(core/src/cli/mod.rs core/src/mcp/mod.rs core/src/storage/mod.rs)
# shellcheck disable=SC2206 # EXTRA_FILE is a space-separated list of repo-relative paths
[ -z "${EXTRA_FILE:-}" ] || TOUCHES+=(${EXTRA_FILE})
PKG=(-p g-mesh --lib)
# A default touch point that a split moved out of the repo path is skipped, not fatal.
_t=()
for f in "${TOUCHES[@]}"; do
  if [ -e "$ROOT/$f" ]; then _t+=("$f"); else echo "skip missing touch point: $f" >&2; fi
done
TOUCHES=("${_t[@]}")
if [ "$TINY" = 1 ]; then PKG=(-p g-mesh-wire --lib); TOUCHES=(wire/src/lib.rs); REPEATS=1; fi

grep -q 1.97.1 <<<"$(cargo --version)" || { echo "cargo is not 1.97.1: $(cargo --version)" >&2; exit 1; }
[ "$DRY" = 1 ] || mkdir -p "$OUT"
cd "$ROOT"

if [ "$PROBE_ONLY" = 1 ]; then TOTAL=$(( ${#TOUCHES[@]} * REPEATS ))
elif [ "$TINY" = 1 ]; then TOTAL=$(( ${#TOUCHES[@]} * REPEATS * 2 ))
elif [ "$NO_COLD" = 1 ]; then TOTAL=$(( ${#TOUCHES[@]} * REPEATS * 2 ))
else TOTAL=$(( 1 + ${#TOUCHES[@]} * REPEATS * 2 )); fi
N=0
SUMMARY="$OUT/summary.tsv"
[ "$DRY" = 1 ] || printf 'stage\trepeat\treal_s\tuser_s\tsys_s\tload_before\n' > "$SUMMARY"

# run_build <stage> <repeat> <cargo args...>
run_build() {
  local stage="$1" rep="$2"; shift 2
  N=$((N+1))
  local load; load=$(uptime | sed 's/.*load averages*: //')
  if [ "$DRY" = 1 ]; then echo "[$N/$TOTAL] $stage #$rep: /usr/bin/time -p cargo $* (load $load)"; return; fi
  [ "$COOLDOWN" = 0 ] || sleep "$COOLDOWN"
  if [ -n "${LOAD_MAX:-}" ]; then
    local waited=0 l1
    while :; do
      l1=$(uptime | sed 's/.*load averages*: //' | awk '{print $1}')
      awk -v l="$l1" -v m="$LOAD_MAX" 'BEGIN{exit !(l<m)}' && break
      [ "$waited" -lt 1200 ] || { echo "load $l1 did not fall below $LOAD_MAX in 20 min" >&2; break; }
      sleep 10; waited=$((waited+10))
    done
    load=$(uptime | sed 's/.*load averages*: //')
  fi
  local tf="$OUT/time-$N.txt"
  /usr/bin/time -p -o "$tf" cargo "$@" > "$OUT/build-$N.log" 2>&1 || { echo "build failed, see $OUT/build-$N.log" >&2; exit 1; }
  local real user sys
  real=$(awk '$1=="real"{print $2}' "$tf"); user=$(awk '$1=="user"{print $2}' "$tf"); sys=$(awk '$1=="sys"{print $2}' "$tf")
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$stage" "$rep" "$real" "$user" "$sys" "$load" >> "$SUMMARY"
  echo "[$N/$TOTAL] $stage #$rep: real ${real}s user ${user}s sys ${sys}s load $load"
}

restore() { [ "$DRY" = 1 ] || git -C "$ROOT" checkout -- "${TOUCHES[@]}" 2>/dev/null || true; }
trap restore EXIT

if [ "$PROBE_ONLY" = 1 ] || [ "$NO_COLD" = 1 ]; then
  [ "$DRY" = 1 ] || cargo build "${PKG[@]}" >&2   # warm-up, not recorded
elif [ "$TINY" = 0 ]; then
  if [ "$DRY" = 1 ]; then echo "rm -rf $CARGO_TARGET_DIR"; else rm -rf "$CARGO_TARGET_DIR"; fi
  run_build cold 1 build "${PKG[@]}" --timings
  if [ "$DRY" = 0 ]; then
    # shellcheck disable=SC2012 # newest by mtime; cargo names these files without spaces
    t=$(ls -t "$CARGO_TARGET_DIR"/cargo-timings/cargo-timing-*.html | head -1)
    cp "$t" "$OUT/cold-timings.html"
    echo "timings html: $OUT/cold-timings.html ($(wc -c < "$OUT/cold-timings.html") bytes)"
  fi
else
  [ "$DRY" = 1 ] || cargo build "${PKG[@]}" >&2   # warm the tiny crate
fi

if [ "$PROBE_ONLY" = 0 ]; then
  for f in "${TOUCHES[@]}"; do
    for r in $(seq 1 "$REPEATS"); do
      if [ "$DRY" = 1 ]; then echo "touch $f"; else touch "$f"; fi
      run_build "touch:$f" "$r" build "${PKG[@]}"
    done
  done
fi

for f in "${TOUCHES[@]}"; do
  for r in $(seq 1 "$REPEATS"); do
    if [ "$DRY" = 1 ]; then echo "append probe $r to $f"
    else printf '\n#[allow(dead_code)] const GM744_PROBE: u32 = %s;\n' "$r" >> "$f"; fi
    run_build "probe:$f" "$r" build "${PKG[@]}"
    [ "$DRY" = 1 ] || git checkout -- "$f"
  done
done

[ "$DRY" = 1 ] && exit 0
echo
echo "== summary ($SUMMARY) =="
awk -F'\t' 'NR==1{next} {k=$1; a[k]=a[k]" "$3; u[k]=u[k]" "$4} END{for(k in a) print k": real"a[k]"  user"u[k]}' "$SUMMARY"
column -t -s$'\t' "$SUMMARY"
