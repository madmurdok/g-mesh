# 0031. Local test runs: lib tests in one process, heavy tests at batch end

## Status
Accepted 2026-10-10 (GM-548, owner decisions Q1-Q4). Measurements, the
global-state audit and the options:
[`gm-548-faster-local-tests.md`](../architecture/gm-548-faster-local-tests.md).

## Context
A verify slice ran `scripts/test-sections.sh run $(scripts/test-select.sh)`
(ADR 0030), the same per-process nextest run CI uses. Locally that cost two
things CI does not feel as much:

- **One process per lib test.** The g-mesh lib has ~1765 tests; on a loaded
  developer machine each process start costs seconds. The whole lib ran in
  733s `real` per process against 146s in one libtest process (238s against
  207s CPU).
- **A few slow tests.** 56 tests took 10s or more in both of two full-suite
  logs (GM-509/S24 and GM-523). They are 26-37% of the summed suite time and
  about half of `core-it`'s wall time (then both integration-test binaries),
  since `core-it` runs at most 2 tests at a time.

CI must keep running everything exactly as before.

## Decision
- **One local entry point, `scripts/test-local.sh`.** A verify slice runs
  `scripts/test-local.sh --base <release-branch>`; the batch-end slice runs
  `scripts/test-local.sh --full` (GM-675: no longer, see the amendment below).
  CI does not call it.
- **The Go plugin's suite is a separate step** (`go test ./...` in
  `plugins/go`, CI's Go job's test command; its `go vet` and `gofmt`
  checks are not run locally; GM-573). It is not a nextest section,
  so `scripts/test-select.sh --go` answers whether a diff needs it: any path
  under `plugins/go/` or a full selection. `--full` always runs it. A failing
  Go test fails the run, and a missing `go` toolchain fails it too, never
  skips.
- **The selected lib tests run in one libtest process per crate**
  (`cargo test -p <crate> --lib -- --exact <names>`; g-mesh, the plugin, sdk
  and wire crates, GM-556). The names come from `cargo nextest list`, so
  section membership, the heavy exclusion and the isolation list each have
  one definition. They are passed per crate because a test name is unique
  only within its binary (plugin-python and plugin-rust share 14). The run has a
  total budget (600s, `G_MESH_LIB_BUDGET_SECS`), because libtest has no
  per-test timeout; `--per-process` sends the lib back to nextest to find a
  hung test. Everything else runs in one `cargo nextest run --profile local`
  whose filter is the selected sections minus the lib part, so no test runs
  in both parts or in neither.
- **Lib tests that write process-wide state stay on nextest** (Q2). The
  `ISOLATED` filterset in `test-local.sh` named the tests that set env vars
  other modules read, plus one that asserts on spawn timing. GM-549 changed
  each writer to take its override as an argument (the
  `cli::model::sources_from` pattern), so the list now holds only the
  spawn-timing test.
- **Heavy tests are skipped by a `local` nextest profile only** (Q4). Its
  `default-filter` excludes one exact `(binary_id, name)` term per heavy test.
  `default` and `ci` are untouched, so CI (the batch-end and release-gate runs), and
  `test-sections.sh check` run and count them as before. The list is static
  and reviewable in git. `--full` runs the same two parts over every section
  under `ci` with `--keep-going` (GM-556; before, `test-sections.sh run
  --profile ci --keep-going all`): the lib part leaves out the `local`
  heavy terms, so the one nextest run executes every heavy test and writes
  the JUnit, and then `scripts/test-heavy-report.py` reads it. Lib tests run
  in libtest have no per-test time, so a non-heavy lib test crossing 10s goes
  unreported. The report names listed tests now under 10s,
  unlisted tests at 10s or more, and listed tests the run did not contain
  (renamed or deleted). The report is a finding for the batch, not a failure.
- **The two random-sequence tests run reduced locally, not skipped** (Q3).
  `G_MESH_CONTAINERS_SEEDS=<n>` takes the first `n` built-in seeds of
  `graph::containers::tests`; `G_MESH_CONTAINERS_SEED` (one seed, replay)
  still wins. `test-local.sh` sets `n=2`; `--full` and CI leave it unset, so
  they run every seed.
- **Leaf core modules select narrower sections, locally only** (Q1). With
  `scripts/test-select.sh --narrow`, which only `test-local.sh` passes, a path
  under `core/src/cli/` selects `core-cli` and `core-it`, one under
  `core-mcp/src/` selects `core-mcp` and `core-it`. `core-it` here is the
  `g-mesh::it` binary only; the `g-mesh::scripts` binary is `core-scripts`
  (GM-671). Its tests reach core only through `daemon::manifest::read_manifest`
  and `languages::CATALOGUE`, so a hand-listed closure (manifest, languages,
  `graph::symbol_links`, `protocol`, `log.rs`, `lib.rs`) selects every core
  section, and any other `core/src/` path selects every core section but
  `core-scripts`. A test-only change narrows further: `core/tests/it/` selects
  `core-it`, `core/tests/scripts/` selects `core-scripts` and `core-it` (whose
  `layout.rs` reads that `main.rs`). Other `core/` paths (fixtures, Cargo.toml,
  build.rs) still select all core sections. A `core/src` -> `it`-module map was
  rejected: 63 `it` modules run the `g-mesh` binary, which reaches all of core
  at run time without an import the graph can see. Without the flag (CI's
  `select` job) every `core/**` path selects all core sections (owner: "Только
  локально, CI как был"); a closure miss is then caught by CI. In both modes
  `scripts/` selects `core-scripts`, and `core/tests/log_line/` adds `sdk`
  (the SDK's `log_line_atomic` test includes its `shared.rs`).
- **A plugin-only change selects that plugin and the core tests that start
  it, locally only** (GM-671). With `--narrow`, a path under `plugins/<p>/`
  other than its `plugin.toml` or `Cargo.toml` (core tests read both) selects
  `plugin-<p>` and the selector `core-spawns-<p>` instead of every core
  section; for `plugins/go/` the Go suite and `core-spawns-go`. Which core test
  starts which plugin is decided at run time by its fixture, not by the call
  graph, so `core-spawns-<p>` reads a checked-in per-module map,
  `scripts/test-plugin-spawns.txt` (`it:<module>` for every `core/tests/it`
  module, `lib:<module>` for the core lib test modules that spawn). The map
  was generated by `scripts/test-plugin-spawns.sh observe`, which wraps the
  real plugin binaries and logs the `NEXTEST_TEST_NAME` each was started
  under, and is kept correct by a static guard in `core-it`
  (`plugin_spawn_map`): every `it` module has a row, and a module whose
  source or fixture names a plugin's extensions lists that plugin. The
  guard cannot see a plugin started through discovery, so a full CI run also
  runs `scripts/test-plugin-spawns.sh check` on Linux (GM-784): one more core
  run with the wrappers installed, failing on a spawn the map lacks. A
  `core-spawns-*` selector is not a section (`list` and `check` ignore it);
  it is printed only while some core section is not selected. Rejected: a
  per-test map (churns with every test, and only a run could guard it) and a
  coarse "all integration tests + core-daemon" rule (keeps ~740 tests a
  plugin change cannot reach, and misses lib spawners outside `daemon::`).

Rejected: `#[ignore]` on heavy tests (CI does not pass `--run-ignored`, so it
would lose coverage); an env gate inside each heavy test (56 edits, and a test
that forgets it runs anyway); a nextest in-process mode (nextest has none);
`cargo test -p g-mesh --lib` (rebuilds against the workspace feature set, and
needs a second copy of the heavy list); a heavy list generated from the last
run's JUnit (not reviewable, depends on another run's file).

### Amendment (GM-675, 2026-10-31)

The batch-end slice no longer runs `test-local.sh --full`. It pushes
`release-<v>` and dispatches ci.yml on it (`gh workflow run ci.yml --ref
release-<v>`), and `scripts/cut-release.sh` runs no suite: it waits for a
green full ci.yml run on the release tip `main` merged (same tree) and tags.
Why: for 4.20.0 the local release run took 5719 s (`run all`) plus 994 s
(doctests, `-p g-mesh`), against 27-35 min on CI runners that are not the
loaded developer machine. What the old local run covered and CI did not, the
workspace doctests and `cargo test -p g-mesh`, now runs in CI's Linux row on
full runs. The heavy-list report reads the aarch64-apple-darwin JUnit of that
run; `test-local.sh --full` remains for a manual run.

### Amendment (GM-797, 2026-12-28)

`core-spawns-<p>` now holds only end-to-end core tests. The tests whose
subject is core behaviour run on the fake plugin (`g_mesh::testkit::test_plugin`,
a discovery root that holds nothing else), and the tests whose subject is a
language's output moved into that plugin's conformance cases or crate tests,
so they run in `plugin-<p>`. A core test that still needs a real plugin
discovers only the plugins it names (`real_plugin_root(&[...])` in
`core/tests/it/common`), never the whole `plugins/` tree. A plugin-only diff
with `--narrow` therefore selects `plugin-<p>` plus a handful of core modules:
6 for typescript, 12 for rust, 5 for python, 1 for gdscript and 7 for go
(17 spawn rows in the map, from 95), all in `core-it` except rust's
`daemon::unlinked_usages_tests` in `core-daemon`. Without `--narrow` (CI)
nothing changed: a plugin diff still selects every core section. The map was
rewritten from an observation (every `it` row reset to `none`, then
`observe --write`); `daemon_plugin_bin_dir` and `go_plugin_fingerprint` are
kept by hand because their plugin copies are not the wrapped binaries.

## Consequences
- The heavy list is now grown from CI timings, which are shorter than local
  ones under load, so fewer tests will be added. A test that fails only on the
  loaded local machine is no longer caught at batch end; it surfaces in some
  later per-task verify, or not at all (GM-675).
- A local run skips the heavy tests and 6 of 8 (sequence) and 2 of 4 (batch)
  containers seeds. A defect only they catch shows up at batch end, not in
  verify.
- One hung lib test stops the whole lib part until the budget kills it, and a
  test that aborts the process hides the rest of the lib's results.
- A new lib test that writes the process environment races its readers in
  the one-process run; it takes its override as an argument instead, or is
  added to `ISOLATED`.
- The heavy list drifts between batches; the `--full` report is how it is
  kept current. A test joins the list when one batch-end run shows it at 10s
  or more, and leaves only after two batch-end runs under 10s: one run on a
  quiet machine understates times that are 2-5x longer under the usual load,
  so a single light run is not enough to send a test back to every verify.
- A `cli`/`mcp` change that breaks another module's lib tests is not caught
  by the local verify run; CI (which does not narrow) catches it: the
  batch-end full run and the release gate's.
