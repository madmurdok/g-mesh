# GM-632: merge the plugin crates' integration-test binaries

Status: design (S1). Follow-up of GM-623
(`docs/design/GM-623-merge-core-test-binaries.md`, merged in 4.11.0 as
ee960d4), decision D5 there.

**Recommendation: no-go (cancel).** The plugin binaries are a fraction of the
link cost GM-623 removed. The estimated gain is about 9 s on Linux and about
30 s on x86_64 macOS per CI job, roughly 10% of a phase GM-623 already cut by
55-63%. On x86 macOS that is inside the runner's 2.3x variance, so a 3+3 A/B
can resolve it only on Linux. Four of the 30 binaries exist on purpose, and two
files re-exec themselves by test name, so the merge carries GM-623's F1 risk
for that small gain. The edit map below is complete in case the owner picks go
(D1).

## What GM-623 measured

CI A/B, 3+3 interleaved runs (base 39052964471, branch 39052964214, GM-623/S19).
"test bins" is the time from the last workspace crate's `Compiling` to
`Finished` in `Build the test binaries` (GM-612's method). Medians, in minutes:

| platform | base | branch | drop | saved |
|---|---|---|---|---|
| Linux | 3.16 | 1.30 | 59% | 1.86 |
| aarch64 macOS | 3.62 | 1.81 | 50% | 1.81 |
| x86_64 macOS | 10.64 | 4.74 | 55% | 5.90 |
| Windows | 6.51 | 2.40 | 63% | 4.11 |

Those minutes came from removing 85 links of about 25 MB each, roughly 2.1 GB
of linked output (87 per-file binaries became `it` at 91 MB and `scripts`).
Both arms built the same 30 plugin binaries, so their cost is inside the
branch arm's 1.30 / 4.74 minutes.

## Today: the plugin integration tests

The counts below are from `cargo nextest list` and file sizes on macOS debug,
in this worktree at fc6654c, recorded in `scratchpad/gm632-s1/list-before.json`.
The code slice re-enumerates them at its own start.

| crate | binaries | tests | MB linked | shared helpers |
|---|---|---|---|---|
| `g-mesh-plugin-sdk` | 8 | 141 | 20.6 | `log_line_atomic.rs` `include!`s `../../../core/tests/log_line/shared.rs`; `fixtures/` |
| `g-mesh-plugin-typescript` | 13 | 322 | 186.8 | `common/mod.rs` (4 users), `no_project_code/mod.rs` (2 users) |
| `g-mesh-plugin-rust` | 5 | 27 | 67.5 | none |
| `g-mesh-plugin-python` | 4 | 15 | 63.3 | none |
| **total** | **30** | **505** | **318** | |

`plugins/go` is Go (`go test`), with no cargo test targets. No plugin
`Cargo.toml` has `[[test]]`, `autotests` or `harness = false`.

Local build, quiet machine (load 2.2-3.2 at start, 8 cores; the build itself
drove the load to 80+). `/usr/bin/time -p` of
`cargo build -p <4 plugin crates> --tests --timings`, with libraries and bins
already built:

- All test targets from cold: real 38.2 s (user 114.4, sys 29.8). The 30
  integration units sum to 113.8 unit-seconds; the 10 lib/bin `(test)` units
  sum to 105.2.
- After `touch plugins/sdk/src/lib.rs`, everything relinks: real 17.2 s (user
  34.6, sys 28.2). The integration units sum to 57.7 unit-seconds (1.0-3.3 s
  each, mostly link). The critical path ends on `g_mesh_plugin_rust "lib"
  (test)` (5.9 s, ending at 16.7 s), not on an integration binary. Locally,
  merging shortens CPU time but barely shortens wall time (estimate under
  4 s).

## Expected gain if done (estimate, GM-623 scaled)

- Layout per the edit map: 30 binaries become 8 (4 merged plus 4 that must stay
  standalone, see "Tests that need their own process"). Linked output goes
  from 318 MB to about 155 MB: merged sizes are close to the largest member
  (sdk ~8, typescript ~22, rust ~21, python ~20), and the standalone binaries
  total ~84 MB. About 165 MB is removed, **~8% of what GM-623 removed**.
- Scaling GM-623's saved minutes by link output (it is the link-bound part of
  the phase):

  | platform | after GM-623 | saved (est.) | share of phase |
  |---|---|---|---|
  | Linux | 1.30 | ~0.15 min (9 s) | ~11% |
  | aarch64 macOS | 1.81 | ~0.15 min | ~8% |
  | x86_64 macOS | 4.74 | ~0.5 min | ~10% |
  | Windows | 2.40 | ~0.33 min | ~14% |

- Cross-check by CPU: the merge saves about 30 of the 57.7 unit-seconds of
  integration links in the local relink. On a 4-vCPU runner that is about
  8-10 s of wall time, which agrees with the Linux row.
- Other effects: about 160 MB less in `target/` per profile, and 22 fewer
  `--list` execs per nextest run (each exec costs seconds on a host with a huge
  `deps/`). The per-test exec count is unchanged.

## Tests that need their own process

Under nextest, the CI and `test-local.sh` runner, every test is its own
process, so merging changes nothing there. Under plain `cargo test`
(README.md:1062, "every crate ... plugins"), each binary runs its tests as
threads of one process. These files rewrite process-global state and say so:

| file | global state | why it is standalone today |
|---|---|---|
| `python/tests/indexing_writes_nothing_and_stays_offline.rs` | `set_var`/`remove_var` (proxies, `VIRTUAL_ENV`, manifest), `set_current_dir` | module doc: "One test in this binary, because it rewrites the process environment" |
| `rust/tests/indexing_writes_nothing_and_stays_offline.rs` | scrubs `CARGO*`/`RUSTC*`, sets `PATH`, `CARGO_HOME`, proxies, `set_current_dir` | same sentence |
| `typescript/tests/indexing_writes_nothing_and_stays_offline.rs` | through `no_project_code::set_environment`/`route_npm_to`: `PATH`, `HOME`, `XDG_CACHE_HOME`, npm vars, cwd | same sentence |
| `typescript/tests/semantic_runs_no_project_code.rs` | same helpers; its 3 tests share the `no_project_code::ENVIRONMENT` mutex | module doc: "rewrite `PATH`, `HOME` and the working directory of this process, so they hold one lock" |

Merged into `it`, any of them would change `PATH`, `HOME` or cwd under every
other test running in that process. So they **stay standalone** top-level
binaries; the guard (below) allowlists exactly these four and forbids those
calls inside `it/`.

Name-based self re-exec (GM-623's F1 class): these files spawn
`current_exe()` with `<test> --exact` and a bare test path. In a merged
binary the name gains a `<file>::` prefix, so the child would run 0 tests and
fail:

- `rust/tests/semantic_runs_no_project_code.rs` `in_its_env` (callers pass
  file-relative paths such as `project_extra_env::...`);
- `python/tests/semantic_runs_no_project_code.rs` `in_its_env`;
- `sdk/tests/log_line_atomic.rs`, through the shared `core/tests/log_line/shared.rs`
  `child_test()`. That one already derives the name from `module_path!()`
  (GM-623 f9bf9d4), so it needs no change.

## Layout (if go)

```
plugins/<crate>/tests/
  it/main.rs          crate doc + placement rule; mod layout; [mod common;]; mod <file>; ... (sorted)
  it/layout.rs        constants + include!("../../../sdk/tests/layout/shared.rs") (sdk: "../layout/shared.rs")
  it/<files>.rs
  <standalone>.rs     only the allowlisted env-rewriting binaries
  fixtures/, no_project_code/   unchanged where they are
plugins/sdk/tests/layout/shared.rs   the guard, shared by the 4 crates
```

| crate | `it` gets | stays top level |
|---|---|---|
| sdk | `bulk_trailer`, `columns`, `fake_plugin`, `id_scheme`, `log_line_atomic`, `lsp_bridge`, `lsp_prepare_reaped`, `toy_conformance` | `fixtures/`, `layout/` |
| typescript | `bodies`, `conformance`, `declarations`, `dependency_audit`, `hop_sites`, `imports`, `open_sites`, `overload_binding`, `project_model`, `resolution_delta`, `units`, `common/` | `indexing_writes_nothing_and_stays_offline.rs`, `semantic_runs_no_project_code.rs`, `no_project_code/` |
| rust | `conformance`, `semantic_pass_measurement`, `semantic_runs_no_project_code`, `workspace_changed` | `indexing_writes_nothing_and_stays_offline.rs` |
| python | `conformance`, `overload_binding`, `semantic_runs_no_project_code` | `indexing_writes_nothing_and_stays_offline.rs` |

Plus every test file GM-630/634/635 add in 4.12.0 (see Interaction), placed
by the same rule: `it/` unless it calls `set_var`/`remove_var`/`set_current_dir`.

## Guard (`plugins/sdk/tests/layout/shared.rs`)

This is core's `core/tests/it/layout.rs` generalized. The file defines
`fn check_layout(tests_dir: &Path, standalone: &[&str], top_dirs: &[&str])`,
and each crate's `it/layout.rs` has one `#[test] fn <crate>_tests_have_the_merged_layout()`
calling it with `env!("CARGO_MANIFEST_DIR")/tests` and its constants. The
checks are the same as core's, including the S14 fixes:

1. Top level: `*.rs` files are exactly `standalone`; directories are exactly
   `top_dirs ∪ {it}`. Dotfiles are skipped and symlinks are not followed.
   Anything else fails by name, with the placement rule in the message.
2. `it/`: the set of `*.rs` files (minus `main.rs`) plus subdirectories with
   `mod.rs` equals the set of `mod <name>;` lines in `main.rs`
   (`#[cfg]`/`#[path]` attributes allowed above them). The check recurses into
   `mod.rs` subdirectories, and a subdirectory without `mod.rs` fails.
3. **New:** no file under `it/` contains `set_var(`, `remove_var(` or
   `set_current_dir(`. This is the reason the standalone list exists, and it
   replaces and widens rust's per-file
   `no_test_changes_the_process_environment_or_working_directory`. Keep that
   test as it is; the shared check supersedes it but costs nothing.
   Exception: the string-literal mention inside that rust test itself (it
   searches for those names). Write the needles there as
   `concat!("set_", "var(")` or allow that one file by name; prefer the
   `concat!` rewrite.

Auto-discovery stays on, as in GM-623: a stray top-level file fails loudly
instead of being silently skipped.

## Edit map (if go)

Line numbers are omitted on purpose: GM-630/634/635 land first.

### Moves (commit 1, moves only: `refactor: move plugin integration tests into one binary per crate`)

`git mv` per the layout table; `git mv plugins/typescript/tests/common plugins/typescript/tests/it/common`.

### Edits (commit 2)

- Each `it/main.rs`: a crate doc stating the placement rule and the run-one-file
  command, then `mod layout;`, then (typescript) `mod common;`, then one
  `mod <file>;` per file, sorted.
- typescript `bodies.rs`, `hop_sites.rs`, `open_sites.rs`, `overload_binding.rs`:
  `mod common;` -> `use crate::common;` (an existing `use common::X;` then
  resolves; else `use crate::common::X;`).
- sdk `it/log_line_atomic.rs`: `include!("../../../core/tests/log_line/shared.rs")`
  -> `include!("../../../../core/tests/log_line/shared.rs")`. The include is
  inside a `#![cfg(unix)]` file, which is fine.
- File-level inner attributes (`#![cfg(unix)]` in python
  `semantic_runs_no_project_code.rs`; `#![allow(clippy::disallowed_macros)]` in
  sdk `lsp_bridge.rs`) stay first in the file: they apply to the module.
- rust and python `it/semantic_runs_no_project_code.rs`, `in_its_env`: pass
  the prefixed name to `--exact`, and keep `ran_marker(test)` on the bare
  name:
  ```rust
  let exact = match module_path!().split_once("::") {
      Some((_, module)) => format!("{module}::{test}"),
      None => test.to_string(),
  };
  command.args([exact.as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1"]);
  ```
  rust's `include_str!("semantic_runs_no_project_code.rs")` is relative to
  the file, which moves with it, so it needs no change.
- `include_str!(concat!(env!("CARGO_MANIFEST_DIR"), ...))` (typescript
  `units.rs`) and every `env!("CARGO_BIN_EXE_*")` are package-level: no change.
- Doc-comment run commands naming a moved binary, e.g. rust
  `semantic_pass_measurement.rs` `--test semantic_pass_measurement -- --ignored`:
  change them to `--test it -- --ignored semantic_pass_measurement::` (cargo
  test) or `--test it -E 'test(/^semantic_pass_measurement::/)'` (nextest).
  Find them with `git grep -n -- "--test " plugins`.

### `.config/nextest.toml`

- `[profile.local]` heavy list: rewrite each moved term
  `binary_id(g-mesh-plugin-<c>::<file>) & test(=<name>)` to
  `binary_id(g-mesh-plugin-<c>::it) & test(=<file>::<name>)`. As of fc6654c
  that covers `rust::conformance` (1 term) and
  `rust::semantic_runs_no_project_code` (7 terms). Leave the terms for the
  standalone binaries unchanged: `typescript::indexing_writes_nothing_and_stays_offline`,
  `typescript::semantic_runs_no_project_code` and
  `rust::indexing_writes_nothing_and_stays_offline`. Re-enumerate the terms at
  the slice's start, because GM-630/634/635 may add some.
- The `kind(test)` daemon-spawning override stays unchanged: merged binaries
  are still `kind(test)`. Grep the other override filters for a plugin
  binary id; none exist at fc6654c.

### `scripts/`

| file | change |
|---|---|
| `ci-junit-summary.py` | add `g-mesh-plugin-{sdk,typescript,rust,python}::it` to `MERGED_BINARIES`; extend `core/tests/scripts/ci_junit_summary_script.rs` with one plugin case |
| `test-sections.sh` | none: plugin sections are `package(...)` (verify `check`) |
| `test-local.sh`, `test-heavy-report.py`, `test-select.sh` | none: generic or path-prefix rules (verify `--dry-run`) |
| `cut-release.sh` | none: its `cargo test` runs only `-p g-mesh` |

### Comments, docs

- Path references to moved files (`plugins/<c>/tests/<file>.rs` ->
  `plugins/<c>/tests/it/<file>.rs`). Decide each by role. Sites as of fc6654c:
  `.github/workflows/ci.yml`; `core/src/{daemon/workspace_reindex.rs, mcp/unlinked_tests.rs, watcher/apply/tests.rs}`;
  `plugins/sdk/{Cargo.toml, src/ids.rs, src/lsp/bridge.rs, src/lsp/client.rs}`;
  `plugins/rust/{Cargo.toml, README.md, conformance/expect.toml, src/semantic.rs}`;
  `plugins/python/{README.md, conformance/expect.toml, src/project/mod.rs}`;
  `plugins/typescript/{conformance/expect.toml, plugin.toml}`; and
  cross-references between the plugin test files. Re-run
  `git grep -noE "tests/[a-z_]+(/mod)?\.rs" -- plugins core/src .github .config README.md CLAUDE.md`.
  Leave `docs/design`, `docs/adr` and `docs/architecture` alone (dated records).
- `CLAUDE.md`, after the GM-623 paragraph: plugin crates have one `it` binary
  each, plus the listed env-rewriting standalones. A new file needs a `mod`
  line, and a test that rewrites the environment or cwd goes top level and
  into the guard's list. Run one file's tests with
  `cargo nextest run -p g-mesh-plugin-<c> --test it -E 'test(/^<file>::/)'`.
- README.md:1062: no change (`cargo test` still covers every crate).

## Same-tests parity method

1. Before (base = the slice's merge-base, after GM-630/634/635):
   `cargo nextest list -p g-mesh-plugin-sdk -p g-mesh-plugin-typescript -p g-mesh-plugin-rust -p g-mesh-plugin-python --run-ignored all --message-format json`.
2. After: the same command on the branch.
3. Map each before row `(g-mesh-plugin-<c>::<file>, <name>)` to
   `(g-mesh-plugin-<c>::it, <file>::<name>)` for a moved file, and keep the
   row as it is for a standalone file. The sets must be equal: 0 missing, and
   the only extras are the 4 new `layout` tests. Lib/bin suites must be
   identical.
4. Filters: every `binary_id(...)`/`test(=...)` term in `.config/nextest.toml`
   matches at least 1 listed test (the existing
   `the_local_profile_skips_exactly_its_heavy_list` plus a one-off check), and
   `scripts/test-sections.sh check` passes.
5. Plain `cargo test -p <each plugin crate>` once (background, with
   `plugin_bins_on_path` as cut-release does), to catch shared-process
   breakage nextest cannot show.

Controls for verify (one per behaviour): (a) a stray
`plugins/rust/tests/stray.rs` makes the rust guard fail by name; (b) an
`it/orphan.rs` without a `mod` line fails; (c) a `std::env::set_var(` added to
one `it/` file fails check 3; (d) reverting the `in_its_env` prefix fails rust
`semantic_runs_no_project_code` child tests (`--run-ignored all` is not
needed; the parents are normal tests); (e) the same for python; (f) removing
the plugin ids from `MERGED_BINARIES` fails the junit test.

## CI measurement method (if go)

The same as GM-623/S19: push the branch, then dispatch `ci.yml` 3 times on the
tip and 3 times on its merge-base, interleaved in the same hour (`gh run
rerun` for attempts 2-3). Fetch logs per attempt with
`gh api repos/<o>/<r>/actions/jobs/<id>/logs` (`gh run view --log` returns
only the latest attempt). Use the boundary parser from GM-623/S6 (`s6/parse.py`
in that session's scratchpad); copy it into this task's scratch first,
because scratchpads are not kept. Per run and platform, record the deps phase,
test-bins phase, build step and job total; compare medians of the raw
test-bins phase and of `test-bins / deps`.

- Arm control: the plugin integration-binary count in `nextest list`, 30
  (base) vs 8 (branch). If the arms do not differ, the measurement says
  nothing.
- Resolution: base Linux spread was 3.12-3.16 min and branch 1.29-1.34, about
  3 s, so a 9 s gain is resolvable on Linux. x86 macOS spread (8.07-15.57
  base) is far wider than the ~30 s expected, so report it but do not judge by
  it. Proposed pass rule (D2): Linux and Windows medians down by at least 5 s,
  and not slower anywhere.

## Interaction with other 4.12.0 tasks

GM-630, GM-634 and GM-635 add tests under `plugins/rust` and `plugins/go`.
The Go tests are not cargo targets and are unaffected. The rust tests either
add `#[test]`s to existing files (moved with them) or add new
`plugins/rust/tests/*.rs` files (placed by the rule, which the guard enforces).
The code slice runs last, after they merge. It enumerates files, tests and
nextest terms at its own start, never from this note's counts, and commits
the moves alone first so rename detection survives.

## Decisions for the owner

**D1. Do it, or cancel.**
Today: plugin crates build 30 integration binaries, 318 MB, about 1/8 of the
link output GM-623 removed.
Change: (recommended) cancel GM-632 and record the numbers. The alternative is
to merge per this map, 30 -> 8 binaries.
Example: on Linux the test-bins phase would go from 1.30 to about 1.15 min. On
x86 macOS, about 4.7 -> 4.2 min, while the same commit's runs varied
8.1-15.6 min on base.
Consequence: cancel means nothing changes and no risk. Go means about 9-30 s
per CI job and 160 MB less in `target/`, at the cost of a ~40-file move, two
re-exec name fixes (GM-623's F1 class), a fourth layout guard, 8 rewritten
filters, and a merge conflict for any open branch that touches
`plugins/*/tests`.

**D2. Pass rule, if go.**
Today: GM-623 used a drop of at least 25% in the test-bins phase.
Change: (recommended) at least 5 s off the Linux and Windows medians and not
slower anywhere. The alternative is to keep 25%, which the estimate (~10%)
would fail.
Example: Linux 1.30 -> 1.15 min passes 5 s and fails 25%.
Consequence: 5 s is small enough that only Linux and Windows can resolve it.
25% would turn a working change into a "failed" verdict.

## Search notes

- Inventory (`mod`, `include!`, `set_var`, `current_exe`/`--exact`, statics)
  is by grep over `plugins/*/tests`. This is non-cross-crate textual
  inventory, and GM-623 found that g-mesh does not link `mod common;` across
  per-file test crates.
- Binary-id filters: grep over `.config`, `scripts`, `.github`, `CLAUDE.md`,
  `README.md`, `docs/adr`.
- Sizes and test counts: `cargo nextest list --message-format json` and
  `binary-path` sizes. Timings: `cargo build --timings` UNIT_DATA.
