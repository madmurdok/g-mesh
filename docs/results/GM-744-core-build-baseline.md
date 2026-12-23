# GM-744 core build baseline (step 0 of GM-718 section 3.1)

Measured 2026-12-17 on `chore/GM-744-core-build-baseline` (release-4.38.0, 0c7add6b), no code change.

## Setup

- Machine: Intel Core i7-1068NG7 @ 2.30 GHz, 8 logical CPUs, 32 GiB, macOS (Darwin 25.6.0). Chrome ran in the background; no other cargo build was running.
- Toolchain: Rust 1.97.1 (the CI pin), `RUSTUP_TOOLCHAIN=1.97.1`; the script asserts `cargo --version`.
- sccache OFF for the measured builds (`RUSTC_WRAPPER=` and `CARGO_BUILD_RUSTC_WRAPPER=` empty): a cache-served cold build measures nothing.
- Target dir: `/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-744/target-measure` (outside the repo; override with `TARGET=`), removed at the start of the cold run. Profile: dev (default, incremental on).
- Commands: `/usr/bin/time -p cargo build -p g-mesh --lib [--timings]`.

## Local build (script output, `run-2026-12-17/summary.tsv`)

| Stage | real s (3 repeats) | median real | user s (median) | sys s (median) | load avg (1/5/15 min) before |
|---|---|---|---|---|---|
| cold, `--timings` | 101.30 | 101.30 | 443.13 | 57.79 | 3.92 7.48 18.80 |
| touch `core/src/cli/mod.rs` | 3.92 / 4.03 / 3.89 | 3.92 | 2.73 | 1.35 | 29.36 16.78 21.23 (first) |
| touch `core/src/mcp/mod.rs` | 3.57 / 3.61 / 3.62 | 3.61 | 2.52 | 1.24 | 25.08 16.28 21.00 (first) |
| touch `core/src/storage/mod.rs` | 3.53 / 3.60 / 3.57 | 3.57 | 2.50 | 1.23 | 21.53 15.81 20.78 (first) |
| probe `core/src/cli/mod.rs` | 3.73 / 3.76 / 3.67 | 3.73 | 2.64 | 1.25 | 7.01 12.30 18.82 (first) |
| probe `core/src/mcp/mod.rs` | 4.06 / 3.72 / 3.76 | 3.76 | 2.67 | 1.26 | 5.68 11.75 18.51 (first) |
| probe `core/src/storage/mod.rs` | 3.75 / 3.65 / 3.71 | 3.71 | 2.61 | 1.25 | 5.44 11.49 18.34 (first) |

What each variant measures:
- touch: mtime change only, no content change. Cargo reruns rustc; incremental finds nothing to redo. This is the fixed floor of one `g-mesh` lib rebuild.
- probe: appends `#[allow(dead_code)] const GM744_PROBE: u32 = <repeat>;` to the file (different value per repeat), builds, restores with `git checkout`. The crate's code really changes (rustc recompiled; a log shows `Compiling g-mesh`), but an unused constant invalidates almost nothing downstream. Probe rows are on the warm target after the touch rows (raw: `run-2026-12-17/summary-probe.tsv`).

Readings:
- Cold: user 443 s over 101 s real is about 4.4 cores busy; nothing was waiting (user is not near 0).
- Incremental: real is about user + sys (3.6 s vs 2.5 + 1.2): CPU-bound, not waiting.
- The 1-minute load average before the touches (19-29) is the tail of the cold build itself, not a competing process; the machine was otherwise idle (the cold build started at load 3.9).
- Probe rows equal the touch floor within noise (3.7 s vs 3.6-3.9 s): an added dead constant does not add measurable work, so the probe does not separate the variants either. It is a second confirmation of the floor, not a sharper signal. A variant that would show module weight must change something others depend on (a signature used across the crate); that is not generic, so the script does not do it.
- The three touch points are indistinguishable (3.6-4.0 s, spread within 0.4 s). A `touch` without a content change gives rustc's incremental cache nothing to recompile, so these are the floor of the rebuild (crate-level setup, query-cache load, codegen reuse, link of the rlib). A real edit costs more. The `cli` touch is about 10% slower than the others, probably noise; with this floor the three points cannot yet show a difference between the modules. If step 3 is judged by this script, expect the metric to be dominated by the fixed floor; add a content-changing variant if a sharper signal is needed.
- Cold `--timings` report: `run-2026-12-17/cold-timings.html` (262 KB).

## CI per-section time (last full run)

Run 49858975135 (workflow_dispatch of `ci.yml`, release-4.37.0 tip 80791d8a, 2026-12-16, success; job "Full test suite ran" success, every section on four platforms). JUnit artifacts `junit-aarch64-apple-darwin` and `junit-x86_64-unknown-linux-gnu`. Test counts are nextest tests per section; "nextest s" is the `<testsuites time>` of that section's JUnit; "step s" is the CI step wall time (includes nextest start-up).

| Section | tests (mac) | mac arm64 nextest s | mac arm64 step s | linux nextest s | linux step s | mac x86_64 step s |
|---|---|---|---|---|---|---|
| core-it | 405 | 428.7 | 433 | 286.2 | 287 | 583 |
| core-scripts | 243 | 53.6 | 57 | 30.5 | 31 | 83 |
| core-mcp | 596 | 24.8 | 26 | 24.5 | 25 | 43 |
| core-daemon | 369 | 52.5 | 54 | 33.9 | 34 | 65 |
| core-cli | 442 | 6.3 | 8 | 4.2 | 5 | 18 |
| core-graph | 220 | 11.6 | 14 | 7.1 | 7 | 18 |
| core-rest | 818 | 17.0 | 18 | 11.9 | 13 | 31 |
| sdk | 194 | 3.4 | 5 | 2.2 | 2 | 9 |
| sdk-lsp | 198 | 43.7 | 44 | 34.2 | 35 | 50 |
| plugin-typescript | 443 | 44.1 | 46 | 39.7 | 40 | 58 |
| plugin-rust | 357 | 67.5 | 70 | 48.7 | 49 | 117 |
| plugin-python | 177 | 8.6 | 11 | 4.3 | 5 | 19 |
| wire | 65 | 0.3 | 2 | 0.1 | 0 | 4 |

CI "Build the test binaries" step: arm64 mac 284 s, x86_64 mac 675 s, Linux 139 s. `core-it` dominates every platform (about 3/4 of nextest time on mac arm64).

## Rerun

```
export PATH="$HOME/.cargo/bin:$PATH" RUSTUP_TOOLCHAIN=1.97.1
docs/results/GM-744/measure-core-build.sh [--dry-run | --tiny | --probe-only] [repo-root]
```

`--probe-only` skips the cold build and touch rows and reuses the warm target (one unrecorded warm-up build); an exit trap restores the probed files. Env: `TARGET`, `REPEATS` (default 3), `OUT` (default `docs/results/GM-744/run-<timestamp>`). Run it as one background job with no other cargo running. CI times: `gh run list --workflow ci.yml`, pick the last `workflow_dispatch` run that succeeded, `gh run download <id> -n junit-aarch64-apple-darwin -D <dir>`, and read the `time` attribute of the root `<testsuites>` in each `junit-<section>.xml`.

## After step 2 (GM-746, g-mesh-base)

Measured 2026-12-17 on `release-4.38.0` at f78f8b87 (merge of GM-746: `g-mesh-base` extracted from core). Same machine, toolchain 1.97.1, sccache off, same target dir and script as the baseline; raw: `GM-744/run-2026-12-17-step2/summary.tsv` and `cold-timings.html`. The script got one optional env, `EXTRA_FILE` (a fourth touch/probe row); the default set is unchanged. Here `EXTRA_FILE=core-base/src/paths.rs`. `cargo build -p g-mesh --lib` now also builds `g-mesh-base`.

Machine state: idle before the run (`uptime` load 3.50/5.31/6.72, no cargo/rustc; Chrome and Terminal in the background, as in the baseline). Cold start load 3.99. The high 1-minute loads before the touch rows are the tail of the cold build, as in the baseline. Rows are CPU-bound: real is about user + sys (3.5 s vs 2.4 + 1.2), so nothing waited.

| Stage | baseline median real s | step 2 real s (3 repeats) | step 2 median real | delta real | step 2 user / sys (median) |
|---|---|---|---|---|---|
| cold, `--timings` | 101.30 | 146.29 | 146.29 | +45.0 (+44%) | 500.80 / 68.30 |
| touch `core/src/cli/mod.rs` | 3.92 | 6.62 / 4.63 / 3.79 | 4.63 | +0.71 | 3.12 / 1.60 |
| touch `core/src/mcp/mod.rs` | 3.61 | 3.49 / 3.50 / 3.51 | 3.50 | -0.11 | 2.37 / 1.23 |
| touch `core/src/storage/mod.rs` | 3.57 | 3.47 / 3.47 / 3.55 | 3.47 | -0.10 | 2.36 / 1.23 |
| touch `core-base/src/paths.rs` (new) | - | 3.97 / 3.98 / 3.95 | 3.97 | n/a | 2.68 / 1.73 |
| probe `core/src/cli/mod.rs` | 3.73 | 3.65 / 3.70 / 3.60 | 3.65 | -0.08 | 2.50 / 1.25 |
| probe `core/src/mcp/mod.rs` | 3.76 | 3.63 / 3.69 / 3.67 | 3.67 | -0.09 | 2.52 / 1.25 |
| probe `core/src/storage/mod.rs` | 3.71 | 3.64 / 3.65 / 3.59 | 3.64 | -0.07 | 2.51 / 1.24 |
| probe `core-base/src/paths.rs` (new) | - | 4.39 / 4.29 / 4.22 | 4.29 | n/a | 2.93 / 1.78 |

Readings:
- Incremental rows in core are unchanged within noise (-0.1 s). The first `cli` touch (6.62 s, then 4.63, 3.79) is the first rebuild after the cold build settling (the machine was still loaded by the cold tail), not a regression; the settled value 3.79 is within 0.2 s of the baseline.
- A change in the base crate costs about 0.4-0.6 s more than one in core (touch 3.97 vs 3.5, probe 4.29 vs 3.65): base plus core are rebuilt. The floor is small, so step 2 gives no measurable incremental gain yet; the touched modules are still in core.
- Cold build is 45 s slower (146 vs 101 s; user 501 vs 443 s). The cold run is single-shot, so the size of the difference is not repeat-checked; the timings report (`cold-timings.html`) shows the split into base and core. Not investigated further in this slice.

### Cold-build A/B check (after step 2)

The single cold run above (101.3 -> 146.3 s) was rechecked with two alternating cold
`cargo build -p g-mesh --lib` runs per arm (Rust 1.97.1, sccache off, fresh target dir each):

| run | commit | real s | user s | sys s | load at start (1/5/15 min) |
|---|---|---|---|---|---|
| base rep1 | af0ec69d (before split) | 106.14 | 419.55 | 53.76 | 8.29 36.60 26.85 |
| step 2 rep1 | f78f8b87 | 155.43 | 563.51 | 73.79 | 12.37 30.28 25.55 |
| base rep2 | af0ec69d (before split) | 156.43 | 563.32 | 72.52 | 32.81 35.99 28.92 |
| step 2 rep2 | f78f8b87 | 138.99 | 556.74 | 71.64 | 53.49 55.06 38.73 |

The same commit took 106 s and 156 s, with user time rising from 420 to 563 s for identical
work: the laptop's clock (thermal throttling under back-to-back builds) dominates. These runs
show no evidence that the split slows the cold build; a cold-build comparison on this machine
needs cool-down between runs and more repeats.

## After step 3 (GM-747, g-mesh-index)

Measured 2026-12-17 on `release-4.38.0` at a854e13d (merge of GM-747: `g-mesh-index`, directory `core-index`, extracted from core; `core/src/storage` moved into it). Same machine, toolchain 1.97.1, sccache off, same target dir; raw: `GM-744/run-2026-12-17-step3/summary.tsv` and `cold-timings.html`.

Script changes (defaults unchanged): optional `COOLDOWN=<seconds>` sleeps before each recorded build (this run: `COOLDOWN=60`; the baseline and step 2 ran with none, i.e. 0). A default touch point that no longer exists is skipped with a note (`core/src/storage/mod.rs` is gone after step 3; the first attempt died on it, its summary is `GM-744/run-2026-12-17-step3-aborted-summary.tsv`, cold 136.45 s). `EXTRA_FILE=core-index/src/storage/mod.rs`. The `load_before` column is read before the cooldown sleep, so it overstates the load at build start.

Machine state: `uptime` at start load 2.3/9.6/14.2 (tail of the aborted first attempt), no rustc running; a brushwork Python process (about 50% of one core) and Chrome ran in the background. After the run: load 2.63/3.12/5.61. Every row is CPU-bound: real is about user + sys (for example cli touch 2.9 s vs 1.9 + 1.1), nothing waited.

| Stage | baseline median real s | step 2 median real s | step 3 real s (3 repeats) | step 3 median | delta vs baseline | delta vs step 2 | step 3 user / sys (median) |
|---|---|---|---|---|---|---|---|
| cold, `--timings` (single run) | 101.30 | 146.29 | 93.60 | 93.60 | -7.7 (-8%) | -52.7 | 426.11 / 56.28 |
| touch `core/src/cli/mod.rs` | 3.92 | 4.63 (settled 3.79) | 3.09 / 2.93 / 2.81 | 2.93 | -0.99 (-25%) | -1.70 | 1.96 / 1.13 |
| touch `core/src/mcp/mod.rs` | 3.61 | 3.50 | 2.78 / 2.76 / 2.80 | 2.78 | -0.83 (-23%) | -0.72 | 1.87 / 1.10 |
| touch `core/src/storage/mod.rs` | 3.57 | 3.47 | file moved | - | - | - | - |
| touch `core-index/src/storage/mod.rs` (same module, new crate) | - | - | 3.55 / 3.51 / 3.41 | 3.51 | -0.06 vs old storage row | +0.04 | 2.38 / 1.70 |
| touch `core-base/src/paths.rs` | - | 3.97 | not run | - | - | - | - |
| probe `core/src/cli/mod.rs` | 3.73 | 3.65 | 2.95 / 2.99 / 2.99 | 2.99 | -0.74 (-20%) | -0.66 | 2.01 / 1.13 |
| probe `core/src/mcp/mod.rs` | 3.76 | 3.67 | 3.03 / 2.91 / 2.94 | 2.94 | -0.82 (-22%) | -0.73 | 1.99 / 1.13 |
| probe `core/src/storage/mod.rs` | 3.71 | 3.64 | file moved | - | - | - | - |
| probe `core-index/src/storage/mod.rs` (same module, new crate) | - | - | 3.82 / 3.85 / 3.77 | 3.82 | +0.11 vs old storage row | +0.18 | 2.67 / 1.76 |

Readings:
- Noise: the spread of the 3 repeats is 0.28 s on the first row (cli touch, whose first repeat follows the cold build) and 0.04-0.12 s on every other row. Differences under about 0.15 s are noise.
- Edits in core (cli, mcp) rebuild about 0.7-1.0 s faster than the baseline (20-25%), 3-4 repeats agree and exceed the spread. user time fell too (1.9 s vs 2.5-2.7 s), so less CPU work was done per rebuild, or the CPU ran faster.
- An edit in `core-index` costs about 0.5-0.9 s more than one in core (touch 3.51 vs 2.8-2.9, probe 3.82 vs 3.0): index plus core are rebuilt. It is equal to the old in-core storage row (3.57 / 3.71) within noise: the module moved to a crate and its rebuild cost did not change.
- Confound: the baseline and step 2 ran without cooldown, this run with 60 s before each build, and the Intel laptop throttles (see the A/B section above). The part of the 0.7-1.0 s gain that comes from a cooler CPU is not separable from this data; the baseline was not rerun with COOLDOWN on the pre-split commit.
- Cold: 93.6 s, a single run (the aborted first attempt of the same commit measured 136.5 s, with the same cooldown): the two runs of one commit differ by 43 s, as in the A/B section. No cold conclusion.

### Gate for steps 4-5

The cli-touch and mcp-touch incremental rebuilds are shorter than the baseline: cli 2.93 s vs 3.92 s (-25%), mcp 2.78 s vs 3.61 s (-23%), probes -0.7 to -0.8 s, against a repeat spread of at most 0.3 s. Storage did not get shorter: its module is the same cost in the new crate (3.51 s vs 3.57 s touch, 3.82 s vs 3.71 s probe). The absolute rebuild is 3 s either way, and the cooldown difference between runs is an unresolved confound for the size of the cli/mcp gain. The cold build and the cold split are not resolved by this data.

### Control: the baseline commit with the same cool-down (after step 3)

The step-3 run used `COOLDOWN=60` and the baseline did not, so the baseline commit
(af0ec69d, before any split) was rerun with the step-3 script, `COOLDOWN=60`, Rust 1.97.1,
sccache off. Raw rows: `docs/results/GM-744/run-2026-12-17-step3-base-cooldown/summary.tsv`.
Median of 3, seconds:

| row | before split, COOLDOWN=60: real / user | after step 3, COOLDOWN=60: real / user |
|---|---|---|
| touch cli | 4.16 / 2.57 | 2.93 / 1.96 |
| touch mcp | 4.75 / 2.80 | 2.78 / 1.87 |
| touch storage (core, then core-index) | 4.08 / 2.77 | 3.51 / 2.38 |
| cold | 100.49 / 420.05 (1 run) | 93.60 / 426.11 (1 run) |

The touch rows of the control ran at load 3-6 and their user time (CPU work, which the clock
speed affects less than idle waits) is steady across repeats. The control's probe rows ran
while something else loaded the machine (load up to 75; real 4-13 s) and are not used.
With the cool-down held equal, the split still makes a core-only change cheaper: user time
-24% (cli) and -33% (mcp), real about 1.2-2 s shorter. A change in the storage module
(now in g-mesh-index) is also slightly cheaper (user 2.77 -> 2.38 s). The cold build does not
differ beyond noise.

## After step 4 (GM-748, g-mesh-embed)

Measured 2026-12-18/19, toolchain 1.97.1, sccache off, `COOLDOWN=60`, one target dir per arm named `*.noindex` (Spotlight skips it). Arm A "after step 4": `ba271339` (GM-748 merge, `core/src/embedding` is now crate `core-embed`). Arm B "control, before step 4": `7dd12b85` (the release commit right before it). The first run of this section (`GM-744/run-2026-12-18-step4-A/`, `-B/`) is discarded: Spotlight (`mds_stores`, about 92% CPU) indexed the target dir and loaded the machine unevenly; its raw dirs are kept. Rerun: `GM-744/run-2026-12-18-step4r-<arm>-<round>/`, combined `GM-744/step4r-combined.tsv`. Script additions: `LOAD_MAX` (wait for the 1-minute load below it, max 20 min) and `--no-cold`. The touch point `core/src/storage/mod.rs` is absent in both arms and was skipped; the extra row is the embedding module (`core-embed/src/lib.rs` in A, `core/src/embedding/mod.rs` in B).

Order: cold + one touch/probe round for A, then B (round 0), then rounds 1-3, each A then B, `--no-cold REPEATS=1`. So the cold row is 1 run per arm and every other row has 4 samples per arm (rounds 0-3).

Machine state: `LOAD_MAX=3` was reached for the cold builds (load 2.7-4.9 at start, 2.9 before each cold build) and for rounds 0 and 3, but in rounds 1 and 2 the load stayed above 3 for the full 20 minutes on 14 builds (5.2-13, once 88.9): another process kept loading the machine, it was not the measurement. The run took 6 h instead of about 1 h. Outliers (real 6-13 s at user+sys inflated) are from those builds; medians are used. Time `user`/`sys` below are medians of the 4 samples.

Seconds, real (median of 4; min in brackets), user / sys:

| Stage | A (step 4) | B (control) | A - B median | A user / sys | B user / sys |
|---|---|---|---|---|---|
| cold, `--timings` (1 run) | 98.64 | 99.37 | -0.7 (noise) | 423.5 / 59.7 | 436.9 / 59.7 |
| touch `core/src/cli/mod.rs` | 3.17 [2.40] | 4.82 [2.57] | -1.65 (B has 3 loaded samples) | 1.90 / 1.21 | 2.35 / 1.59 |
| touch `core/src/mcp/mod.rs` | 2.80 [2.64] | 3.17 [2.58] | -0.37 | 1.82 / 1.17 | 2.12 / 1.23 |
| touch embedding | 3.32 [2.78] | 3.01 [2.55] | +0.31 | 2.13 / 1.65 | 2.00 / 1.18 |
| probe cli | 2.93 [2.45] | 3.19 [2.67] | -0.26 | 1.93 / 1.17 | 2.12 / 1.18 |
| probe mcp | 2.71 [2.47] | 3.06 [2.78] | -0.35 | 1.81 / 1.10 | 2.04 / 1.19 |
| probe embedding | 4.27 [3.03] | 3.02 [2.81] | +1.25 (one A sample 12.9 s) | 2.52 / 1.82 | 2.05 / 1.16 |

Readings:
- Cold is equal (98.6 s vs 99.4 s, one run each at load under 3).
- Core-only edits (cli, mcp) are slightly cheaper after step 4: user time 1.8-1.9 s vs 2.0-2.1 s (about -10%) and real 0.3-0.4 s on the clean rows, and the minimum samples agree for 4 of 4 cli/mcp rows (2.40-2.64 vs 2.57-2.78). The gain is about the size of the noise on a single sample (spread of clean samples 0.2-0.4 s), so it is small but consistent in direction. It is far smaller than the step-3 gain (20-25%).
- The embedding module did not get cheaper in its new crate: touch 3.32 vs 3.01 s median and 2.78 vs 2.55 s minimum (A slower by 0.2-0.3 s, user 2.13 vs 2.00), probe 3.03 vs 2.81 minimum. Touching `core-embed` rebuilds it and then core, as storage after step 3. The probe median (4.27 s) is driven by loaded samples; the minima say about +0.2 s.

### Gate for step 5 (GM-749)

Step 4 did not cut the cold build (98.6 s vs 99.4 s) and did not cut the embedding edit (it costs 0.2-0.3 s more, near noise). It cut core-only edits (cli, mcp) by about 0.3-0.4 s real and 10% user time, with the direction consistent across rows but the size within the run-to-run spread of loaded samples. Most of the rebuild gain was already taken by steps 2-3. The numbers do not support step 5 on build-time grounds alone: another 0.3 s per core edit at best, against a 3 s rebuild. If step 5 is justified, it is by other reasons (boundaries, ownership), not build time.

## Step 5 (GM-749, g-mesh-mcp)

Measured 2026-12-22/23 with the step-4r protocol: toolchain 1.97.1 (the script's pin, kept for comparability; CI is now on 1.100.1), sccache off, `COOLDOWN=60`, `LOAD_MAX=3`, one `*.noindex` target dir per arm, `REPEATS=1`. Arm A "after step 5": `df241778` (`core-mcp/` is crate `g-mesh-mcp`). Arm B "control, before step 5": `release-4.41.0` (`5c7bf677`, mcp still in `core/src/mcp`). Order: cold + round 0 for A then B, then rounds 1-3 (`--no-cold`), each A then B: 1 cold run per arm, 4 samples per other row. Raw runs: `GM-744/run-2026-12-22-step5-<arm>-<round>/` (summary and time files; build logs not kept), combined `GM-744/step5-combined.tsv`. Script change: `EXTRA_FILE` takes a space-separated list (needed for the two extra touch points). Touch points: `core/src/cli/mod.rs`, `core-embed/src/lib.rs` (both arms), mcp root (`core-mcp/src/lib.rs` in A, `core/src/mcp/mod.rs` in B); `core/src/storage/mod.rs` is absent in both.

Machine state: nothing else building; load before builds 2.3-3.0 on most samples, but some were 3.5-9.6 (the 20-minute `LOAD_MAX` wait gave up) and the B cold build started at load 5.24. The run ended at load 2.7 (`uptime` at the end). Seconds, real, median of 4 (min in brackets), user / sys medians from `/usr/bin/time -p`:

| Stage | A (step 5) | B (control) | A - B median | A user / sys | B user / sys |
|---|---|---|---|---|---|
| cold, `--timings` (1 run) | 89.36 (load 2.8) | 149.17 (load 5.2) | not comparable | 417 / 52 | 554 / 75 |
| touch cli | 2.94 [1.98] | 4.46 [2.62] | -1.5 | 1.33 / 1.08 | 2.06 / 1.41 |
| touch mcp root | 5.65 [2.81] | 3.19 [2.62] | +2.5 (min +0.2) | 2.29 / 2.25 | 1.92 / 1.19 |
| touch embedding | 6.21 [3.40] | 4.88 [3.07] | +1.3 (min +0.3) | 2.58 / 2.75 | 2.24 / 1.80 |
| probe cli | 2.92 [2.06] | 3.58 [2.76] | -0.7 | 1.44 / 1.09 | 2.10 / 1.25 |
| probe mcp | 4.57 [3.63] | 3.33 [2.76] | +1.2 (min +0.9) | 3.42 / 2.49 | 2.04 / 1.12 |
| probe embedding | 6.24 [3.86] | 5.60 [3.38] | +0.6 (min +0.5) | 2.97 / 2.79 | 2.60 / 1.92 |

Reading vs step 4: the cold build cannot be compared here (B started at load 5.2 and took 149 s against A's 89 s at load 2.8; step 4 had both at about 99 s), so step 5 shows no cold effect either way. Core-only edits (cli) are cheaper again, by 0.7-1.5 s median and 0.6-0.7 s min, user time 1.3-1.4 s vs 2.1 s (about -35%): more than step 4's 0.3-0.4 s, because core now holds less code. Edits to the moved module are not cheaper: touching or changing the mcp root costs the same or more after the move (minimum 2.81 vs 2.62 s touch, 3.63 vs 2.76 s probe), since the edit rebuilds `g-mesh-mcp` and then core; the A medians are inflated by loaded samples (sys 2-2.8 s vs 1.1-1.2 s). The embedding row, whose code did not move, shows A slower by 0.3-0.5 s at the minimum with higher sys time, which suggests a residual machine effect on arm A of about that size rather than a step-5 cost. Net: step 5 cut core-only incremental time by roughly a third in user time and did not cut the cold build or the mcp edit loop.
