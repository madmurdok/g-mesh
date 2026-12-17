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
