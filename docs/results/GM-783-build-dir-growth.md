# GM-783: build-directory growth under Rust 1.100

Measured 2026-12-21, rustc 1.100.1, cargo-nextest present but `cargo test` used,
`rustc-wrapper = sccache`, macOS default `split-debuginfo=unpacked`. Branch
`release-4.41.0` at `d9c9741c`. Method of the old rule: `gm-538-deps-growth.md`
(count `target/debug/deps`, `cargo clean` above ~25k entries).

## Layout under 1.100

`target/debug/deps` does not exist. `target/debug` holds `build/`,
`incremental/`, `examples/` (empty). Every unit has its own directory
`build/<pkg>/<unit-hash>/{fingerprint,out}`; objects (`*.rcgu.o`), rlibs and
test binaries live in `out/`. A test binary is `build/g-mesh/<hash>/out/it-<hash>`;
the hash is stable across source edits, so **no stale test-binary hashes
accumulate** (16 units before and after 8 rebuilds, 3 `it-*` files). What
accumulates is `.rcgu.o` files inside the one unit's `out/`.

## Observation (read-only, no builds)

| target | build/ files | build/ KB | incremental/ files | incremental/ KB | largest unit `out/` |
|---|---|---|---|---|---|
| main checkout `g-mesh/target` | 9,369 | 2,234,360 | 2,395 | 1,273,348 | 259 files (`g-mesh/902f...`, `g-mesh/dc41...`) |
| worktrees GM-735, GM-779, GM-783 | no `target/` | | | | |
| worktree GM-785 | `target/release` only, no `debug` | | | | |

The main checkout has built only lib/bin units (no test binary), so it shows
one set of objects per unit (<=259 files per `out/`).

## Growth experiment

Throwaway worktree (detached at `release-4.41.0`), `target/` seeded with
`cp -c -R` of the main checkout's. Each round appends a comment line to
`core/src/lib.rs`, then `cargo test -p g-mesh --test it --no-run`. After each
round: file counts, `du -sk target/debug`, and `/usr/bin/time -p <it binary>
--list` three times. Script: one background run. Summary (`real`/`user` in s;
runs 1/2/3):

| step | build/ files | g-mesh pkg files | incr files | debug KB | load avg (1/5/15) | real 1 / 2 / 3 | user |
|---|---|---|---|---|---|---|---|
| r0 (seed + first build) | 8,634 | 1,140 | 3,837 | 4,799,888 | 71 / 160 / 115 | 5.96 / 0.06 / 0.09 | 0.02 |
| r1 | 9,151 | 1,657 | 3,837 | 4,779,168 | 53 / 147 / 112 | 3.76 / 0.06 / 0.06 | 0.01-0.02 |
| r2 | 9,668 | 2,174 | 3,837 | 4,783,664 | 39 / 132 / 108 | 4.59 / 0.06 / 0.06 | 0.02 |
| r3 | 10,185 | 2,691 | 3,837 | 4,772,648 | 28 / 122 / 105 | 5.10 / 0.07 / 0.09 | 0.02 |
| r4 | 10,702 | 3,208 | 3,837 | 4,772,652 | 32 / 112 / 102 | 4.13 / 0.07 / 0.06 | 0.01 |
| r5 | 11,219 | 3,725 | 3,837 | 4,772,648 | 50 / 108 / 101 | 10.38 / 0.12 / 0.08 | 0.02 |
| r6 | 11,736 | 4,242 | 3,837 | 4,772,648 | 44 / 103 / 99 | 3.56 / 0.08 / 0.05 | 0.01 |
| r7 | 12,253 | 4,759 | 3,837 | 4,772,648 | 36 / 96 / 97 | 4.60 / 0.09 / 0.06 | 0.01 |
| r8 | 12,770 | 5,276 | 3,837 | 4,772,648 | 31 / 90 / 95 | 3.08 / 0.07 / 0.10 | 0.01 |
| after prune | 5,765 | 628 | 3,837 | 4,454,920 | 30 / 89 / 95 | 0.04 / 0.04 / 0.04 | 0.01 |

Growth is +517 files per round, linear, all in the `g-mesh` package's unit
`out/` (plus a few per other workspace crates); `incremental/` is flat. The
prune deleted 7,005 of 7,768 `.rcgu.o` (763 referenced) and freed ~318 MB.
`debug` bytes barely grow (~0): the stale objects are small, the file count is
the thing that grows.

## Latency

Warm runs (2nd and 3rd) stay 0.05-0.12 s, `user` 0.01-0.02, from 1,140 to 5,276
files in the package dir: no slope. The first run after each link is 3-10 s
at `user 0.01-0.02` in every row including r0 (1,140 files), so it is not
explained by entry count; it is a one-time wait on a freshly linked binary
(not investigated further; the prune row has no fresh link, so it shows no
first-run wait, and that is not an effect of the prune).

Skew: load average was 28-160 throughout (other agents building), so absolute
values are indicative; the fresh-link wait varies 3-10 s with no trend against
load either.

## Comparison with gm-538

gm-538 saw 0.36-0.93 s at 24k-72k entries in one directory (`deps`) and a
0.52 vs 0.41 s difference at 31k vs 22k. Under 1.100 no directory exceeds ~5.3k
entries even after 8 rebuilds, because files are split across per-unit
directories, and exec latency is flat (0.06-0.1 s) up to that size. The old
mechanism (one huge flat directory) is gone; the old growth cause (new
`.rcgu.o` set per recompile) is unchanged.

## Verdict and proposed rule

The directory whose entry count would predict latency is the largest unit
`build/<pkg>/<hash>/out`; for g-mesh that is the `g-mesh` package unit, +517
entries per core rebuild. Latency showed no dependence at up to 5.3k. No
threshold is justified by these numbers (an extrapolation to gm-538's
~25k-per-directory regime would need ~48 more rebuilds per unit).

Proposed rule (replaces the "~25k deps entries" rule):

> Do not count directory entries: under Rust 1.100 there is no `target/debug/deps`
> and exec latency stayed flat at 5k files per unit directory. Run
> `scripts/prune-stale-objects.sh` (or `cargo clean --profile dev`) only when
> disk is the problem; per-unit stale objects grow ~500 files per core rebuild.

Or, if a numeric trigger is wanted anyway: `find target/debug/build/g-mesh -type f
| wc -l` above 25,000.
