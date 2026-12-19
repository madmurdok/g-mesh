# GM-771: test binaries under cargo 1.100's build-dir layout

Design note (slice S1). No production code changed in this slice.

## 0. What changed in cargo, and the evidence

Cargo 1.100 (2026-11-12) changed the **default** layout of intermediate
artifacts; no config is involved. This repository sets no `build-dir`
(`.cargo/config.toml` holds only `[env] G_MESH_HOME`; `~/.cargo/config.toml`
only `rustc-wrapper = sccache`; no `CARGO_BUILD_BUILD_DIR` in the environment).

Sources (the cargo book shipped with the local stable toolchain,
`~/.rustup/toolchains/stable-x86_64-apple-darwin/share/doc/rust/html/cargo/`):

- `CHANGELOG.html`, Cargo 1.100, Changed: "Cargo now uses a new directory
  layout for intermediate build artifacts. [...] Tools that inspect the build
  directory may need to use Cargo's JSON messages to locate build artifacts
  instead of relying on the build directory layout. The layout is not a stable
  interface and is subject to change." (rust-lang/cargo#17354; until 1.99 it
  was nightly-only `-Zbuild-dir-new-layout`).
- `reference/build-cache.html`: final artifacts (bins of bin crates) stay in
  `target/<profile>/`; intermediate ones (test binaries included) live in the
  build-dir; "The build-dir layout was changed in Cargo 1.100.0" (#15010).
- `CHANGELOG.html`, Cargo 1.94: `CARGO_BIN_EXE_<name>` is also set **at
  runtime** (#16421), still only for integration tests and benches.
- `reference/environment-variables.html`: `CARGO_BIN_EXE_<name>` exists only
  for integration tests/benches of the package that owns the binary.

Toolchains on this machine: `/opt/local/bin/cargo` = 1.100.0 (first on
`PATH`), rustup's default `stable` = **1.100.1**, rustup `1.97.1` installed
(CI pin `RUST_VERSION: "1.97.1"`, `.github/workflows/ci.yml:327,1098,1313`).
So a plain `cargo` here is already 1.100; only `cargo +1.97.1` gives the old
layout.

Observed layout (section 6), host build, `CARGO_TARGET_DIR=<wt>/target-1100`:

| artifact | 1.97.1 | 1.100 |
|---|---|---|
| `g-mesh`, `g-mesh-plugin-*`, `g-mesh-fake-plugin` | `target/debug/` | `target/debug/` (unchanged) |
| lib unit-test binary of `g-mesh` | `target/debug/deps/g_mesh-<h>` | `target/debug/build/g-mesh/<h>/out/g_mesh-<h>` |
| integration test `it` | `target/debug/deps/it-<h>` | `target/debug/build/g-mesh/<h>/out/it-<h>` |
| sdk `toy_conformance` | `target/debug/deps/toy_conformance-<h>` | `target/debug/build/g-mesh-plugin-sdk/<h>/out/toy_conformance-<h>` |
| `*.rcgu.o` | `target/debug/deps/` | `target/debug/build/<pkg>/<h>/out/` (4815 files, all in `out/`) |
| `target/debug/deps/` | exists | **absent** |
| `CARGO_BIN_EXE_g-mesh` (baked into `it`) | `target/debug/g-mesh` | `target/debug/g-mesh` (unchanged) |

`<h>` is a 16-hex unit id; the package directory is the package name
(`g-mesh`, `g-mesh-plugin-sdk`). Note the directory `build/g-mesh/` has the
same name as the binary.

The whole problem is therefore: **code that derives the profile directory
from a test binary's own path** (`current_exe()`). Anything that uses
`CARGO_BIN_EXE_*` or a final binary's own path keeps working.

## 1. Inventory

Code (callers found with g-mesh, see "Sources of the inventory" below):

- `core-index/src/plugin_manifest.rs:41-47` `bin_dir_of`: steps over a parent
  named `deps` only. Under 1.100 a test binary's dir is `.../build/<pkg>/<h>/out`,
  returned as is. Breaks every `${G_MESH_BIN_DIR}` expansion done inside a test
  process.
- `core-index/src/plugin_manifest.rs:34-36` `current_bin_dir`: the only caller
  of `bin_dir_of`; in production the real `g-mesh` sits in `target/<profile>/`
  or an install dir, unaffected.
- `core-index/src/plugin_manifest.rs:455` `read_manifest` -> `resolve_command`
  with `current_bin_dir()`: in a lib test process (core's in-process daemon)
  every bundled/fake plugin command resolves under `.../out/`. Breaks plugin
  spawns in core's lib tests ("g-mesh-fake-plugin does not exist" and missing
  bundled plugins).
- `core-index/src/test_plugin.rs:706-720` `write_options`: asserts
  `current_bin_dir()/g-mesh-fake-plugin` exists. The 189 failures (reproduced
  as T1).
- `core-index/src/test_plugin.rs:671-680` `point_at_a_missing_binary`: returns
  `current_bin_dir()/<missing>`; consistent with the resolver so its tests may
  still pass, but the path is under `out/`.
- `core/tests/it/orphaned_daemon.rs:480-502` `daemon_from_a_copy_of_the_binary`:
  copies plugins found in `current_bin_dir()`; reproduced failing (T4, "failed
  to copy .../build/g-mesh/<h>/out/g-mesh-plugin-typescript"). Three tests use it
  (lines 518, 572, 607).
- `plugins/sdk/src/testing.rs:459-469` `core_binary_near_this_test`: searches
  `g-mesh` in the first 3 ancestors of the test binary; under 1.100 it is the
  5th. Breaks every conformance test of every plugin crate ("could not find the
  `g-mesh` binary", T3). Its doc comment (lines 459-463) and the module doc
  (`testing.rs:47-50`) describe `deps/`.
- `core-index/src/plugin_manifest/tests.rs:567-572`
  `bin_dir_of_steps_over_a_cargo_test_deps_directory`: pure, synthetic path;
  passes on both, pins only the old arm.
- `core-index/src/plugin_manifest/tests.rs:578-591` and `:835-845`: compare a
  manifest's resolved command with `current_bin_dir()`, both from the same
  function; pass on both layouts without checking the directory is right.
- `core-index/src/plugin_manifest/tests.rs:20-30`
  (`the_installed_root_sits_beside_the_executable...`): uses the exe's parent
  directly; layout-independent, passes.
- `core/src/daemon/plugin.rs:368` `missing_workspace_binary_hint`: keys on a
  `target/<profile>/` path shape; after the fix commands resolve there again.
  Under 1.100 without the fix, the hint silently does not fire in lib tests.
  Nothing to change.
- `CARGO_BIN_EXE_*` users (60+ files in `core/tests/it/`, plugin crates'
  tests, `plugins/sdk/tests/*`): unaffected (T2 passed).
- Other `current_exe()` uses (`plugins/python/src/semantic.rs:384`,
  `plugins/rust/src/semantic.rs:1009`, `plugins/sdk/src/manifest.rs:199`,
  `core/src/shim.rs:523`, `core/src/daemon/build_stamp.rs:146`,
  `core/src/daemon/lifecycle.rs:890`): use their own path, not the profile dir;
  unaffected.

Scripts, config, CI:

- `scripts/prune-stale-objects.sh:36-40`: no `<target>/debug/deps` -> prints
  "nothing to do" and exits 0 (observed). Its Python (lines 42-124) also only
  counts `.rcgu.o` in `deps/` and only references whose dirname is `deps`.
  Breaks silently: under 1.100 nothing is ever pruned (the GM-538 growth, if it
  recurs in `build/<pkg>/<h>/out/`, goes unchecked).
- `scripts/test-sections.sh:253`, `scripts/test-local.sh:187`,
  `scripts/new-task-worktree.sh:125`: call the prune script; inherit its no-op.
- `scripts/new-task-worktree.sh:103-125`: clones `target/debug` whole, which
  contains `build/`; works.
- `scripts/test-plugin-spawns.sh:13,30,61`: wraps `target/debug/g-mesh-plugin-*`
  (final artifacts, unchanged); only the comment "re-links from deps/" is stale.
- `scripts/test-local.sh:112`, `scripts/test-sections.sh:255`: use
  `<target>/nextest/`; unaffected.
- `.config/nextest.toml:11`: comment mentions `target/debug/deps/`; no setting
  depends on it.
- `core/tests/scripts/prune_stale_objects_script.rs`,
  `new_task_worktree_script.rs`, `test_plugin_spawns_script.rs`: synthetic
  `deps/` fixtures; pass on both, pin only the old layout.
- `.github/workflows/ci.yml:327,1098,1313`: `RUST_VERSION: "1.97.1"` keeps CI on
  the old layout; no workflow step names `deps/`. Bumping the pin to >=1.100
  breaks the core lib, core-it (orphaned_daemon) and every conformance section.

Sources of the inventory (g-mesh, main checkout index, Rust semantic tier
absent, so no `x.foo()` receiver edges; none of these are method calls):

- `find_callers(bin_dir_of)` -> `current_bin_dir` only (complete).
- `find_callers(current_bin_dir)` -> `read_manifest`, `point_at_a_missing_binary`,
  `write_options`; `unlinkedUsages`: `core/tests/it/orphaned_daemon.rs` (1),
  confirmed by grep at line 485.
- `find_references(core_binary_near_this_test)` -> `PluginCheck::resolve_core_binary`
  (complete).
- `find_references(installed_bundled_root)` -> `bundled_roots`; unlinked
  `core/src/cli/plugin_install.rs` (production, exe's own dir, unaffected).
- `find_definition(missing_workspace_binary_hint)` for the path-shape check.
- grep (scripts, toml, yaml, and a sweep for `"deps"`, `current_exe()`,
  `CARGO_BIN_EXE`, `target/debug` over `*.rs`).

## 2. Options

**A. Recognise both layouts in `bin_dir_of`.** Add a second arm: if the
parent is `out`, and the 4th ancestor of the exe is named `build`, return the
5th ancestor (`<profile>/build/<pkg>/<h>/out/<exe>` -> `<profile>`). Same
precedent as the existing `deps` arm. For the SDK, search 5 ancestors instead
of 3 (or apply the same rule).
- Works on 1.97.1 (old arm kept) and 1.100. Windows: pure path components,
  `.exe` irrelevant; identical.
- Risk: cargo calls this layout unstable. A future change makes the arm miss
  and tests fail loudly with the existing "does not exist" message, never
  resolve somewhere plausible-but-wrong. Production false positive needs a real
  `g-mesh` installed at `.../build/<x>/<y>/out/g-mesh`: practically nil, same
  class as today's `deps` arm.
- Does not cover a separately configured `build.build-dir` (test binaries in
  build-dir, final binaries in target-dir). Neither does today's code.
- Cost: ~10 lines + pure tests. No build-time cost.

**B. `CARGO_BIN_EXE_<name>`.** Set at compile time (and since 1.94 at runtime)
only for integration tests/benches, and only for binaries of the same package.
- Does not reach the failing sites: core's lib unit tests (the 189) get no
  `CARGO_BIN_EXE_*`; `g-mesh-fake-plugin` belongs to `g-mesh-plugin-sdk`, not to
  `g-mesh`; plugin crates' conformance tests get no `CARGO_BIN_EXE_g-mesh`.
  Could fix `orphaned_daemon` only (`Path::new(BIN).parent()`), which is worth
  doing anyway as a small hardening (it already has `BIN`).
- Works on both toolchains and Windows; it is the cargo-blessed interface.

**C. A build script exporting the profile dir.** `core-index/build.rs` emits
`cargo:rustc-env=...` derived from `OUT_DIR`.
- `OUT_DIR` is itself in the build-dir and its shape changed too, so this is
  option A's guess moved to build time; it also bakes a developer path into the
  production binary, adds a build script to a crate on the hot rebuild path,
  and still misses a separate `build-dir`. Rejected.

**D. Ask cargo at test time** (`cargo metadata` `target_directory` or the
JSON artifact messages the changelog recommends). Exact, layout-proof, but
needs the right `cargo` on `PATH` in every test process (the toolchain mix
above shows that is not a given), costs ~100 ms+ per call, and does not map
target-dir -> profile (`debug` vs `release`, `--target <triple>`). Rejected for
the per-process lookup; it is the right tool for scripts (see prune).

**E. Explicit override knob** (e.g. honour a `G_MESH_BIN_DIR` env var in
`current_bin_dir`, set by test harness scripts). Layout-proof but every way
of running tests (`cargo test`, nextest, IDE, CI) must set it, or tests fail;
`.cargo/config.toml` `[env]` cannot express "`$CARGO_TARGET_DIR/debug`".
Useful only as an escape hatch next to A; the SDK already has one
(`G_MESH_BIN`). Not recommended as the fix.

## 3. Recommendation and edit map

Option A, plus B for `orphaned_daemon` as a cheap hardening. Prune script:
separate follow-up (owner decision, section 5).

Edit map:

1. `core-index/src/plugin_manifest.rs:38-47` `bin_dir_of`: keep the `deps` arm;
   add the `out`/`build` arm (parent named `out` and `exe.ancestors().nth(4)`
   named `build` -> `exe.ancestors().nth(5)`). Do not require the hash dir to be
   16 hex (cargo may change it); require the two names. Update the doc comment
   to name both layouts (present tense, no history).
2. `plugins/sdk/src/testing.rs:459-469` `core_binary_near_this_test`: split
   into a pure `core_binary_near(exe: &Path) -> Option<PathBuf>` called with
   `current_exe()`, searching ancestors `skip(1).take(5)` for a **file**
   named `g-mesh`/`g-mesh.exe` (`build/g-mesh/` is a directory of that name;
   `is_file()` already excludes it, keep it that way). Update its doc and the
   module doc at `testing.rs:47-50`.
3. `core/tests/it/orphaned_daemon.rs:480-502`: take `built_dir` from
   `Path::new(BIN).parent()` instead of `manifest::current_bin_dir()`.
   Note the filter compares against commands the test process resolved via
   `current_bin_dir`, so keep both consistent: after edit 1 both are
   `target/debug`; assert they are equal rather than silently filtering.
4. Comments only: `.config/nextest.toml:11`, `scripts/test-plugin-spawns.sh:30`.

Read for context: `plugin_manifest::resolve_command` (same file, the
`${G_MESH_BIN_DIR}` expansion), `test_plugin::write_options` (`:706`),
`testing::choose_core_binary` (`testing.rs:444`), existing test
`plugin_manifest/tests.rs:567-572`.

Not changed: `missing_workspace_binary_hint`, `bundled_roots`,
`installed_bundled_root`, CI pin (until section 5 is decided).

## 4. Behaviours to pin, and controls

| # | behaviour | test | control revert (code) |
|---|---|---|---|
| B1 | a 1.100 test exe path `<p>/build/<pkg>/<h>/out/<name>-<h>` maps to `<p>` | pure test next to `plugin_manifest/tests.rs:567` | delete the new arm in `bin_dir_of` -> fails |
| B2 | old `<p>/deps/<name>-<h>` still maps to `<p>`; a real binary `<p>/g-mesh` maps to `<p>` | existing test `:567-572` (keep) | delete the `deps` arm -> fails (already pinned; no new control needed unless edit 1 restructures it, then run it) |
| B3 | no false step-over: `/x/out/g-mesh` (no `build` 4 up) and `/x/build/a/out/g-mesh` (too shallow) map to their parent | pure test | loosen the arm to "parent named `out`" -> fails |
| B4 | the SDK finds `g-mesh` 5 ancestors up from a 1.100-shaped test exe, and does not take the directory `build/g-mesh` | `core_binary_near` on a tempdir with both layouts | `take(5)` -> `take(3)` fails; drop `is_file()` (use `exists()`) fails |
| B5 | `orphaned_daemon` copies plugins from `BIN`'s directory | covered by the existing three tests | revert edit 3 to `current_bin_dir()` -> fails only under 1.100: not a CI control; record as a manual 1.100 check |

Controls for the tests slice: B1, B3, B4 (two reverts in one build, they are
in the same crate). B2 only if edit 1 touches the `deps` arm.

End-to-end check (verify slice, manual, not a CI control): rerun section 6's
T1, T3, T4 with `/opt/local/bin/cargo` in a separate `CARGO_TARGET_DIR`; all
three must pass, T2 must still pass. Also rerun one core-lib and one sdk test
under `cargo +1.97.1` to show the old layout still works.

## 5. Owner decisions

These are written for someone who has not read the code.

**D1. Should CI also test with the new Rust (1.100)?**
Problem: CI builds g-mesh with Rust 1.97.1, so it cannot see this kind of
break. Rust 1.100 moved where test programs are stored, and our tests found
their helper programs by looking next to themselves; on 1.100 about 190 tests
fail. Every developer who installs the current Rust hits this, and the day CI
moves to a newer Rust, the release pipeline stops.
- **Option 1 (Recommended): one extra CI job on Linux with the newest stable
  Rust, running only the test groups that start helper programs** (core's
  internal tests, the plugin-kit tests, one plugin's conformance test). About
  +12-15 runner minutes per full CI run (cold build ~4-8 min plus ~3-5 min of
  tests; a Linux runner is the cheapest). Benefit: the next layout change in
  Rust is caught the week it ships, not when we bump. Risk: a new Rust release
  can turn this job red for reasons unrelated to our change; mark it
  "allowed to fail" so it warns without blocking a release.
- **Option 2: bump CI to 1.100 now instead of 1.97.1, after this fix.** No
  extra minutes, and CI matches what developers run. Risk: a Rust bump also
  brings new compiler warnings/lints (lint job is strict) and other changes on
  all four platforms at once; it is a separate task of its own size.
- **Option 3: no CI change.** Free. Risk: we only learn about the next such
  change from a developer's broken local run, as happened here.

**D2. Old-object cleanup on Rust 1.100.**
Problem: a helper script deletes stale compiled pieces that pile up in the
build folder (they once reached ~96,000 files and slowed every test start by
seconds). On Rust 1.100 the pieces live in a different folder, so the script
now finds nothing and silently does nothing. Fixing it needs a measurement
first (do pieces still pile up in the new layout?) and a rewrite of the
scanning part.
- **Option 1 (Recommended): a separate follow-up task**, measured after a few
  days of 1.100 use. Benefit: GM-771 stays small and fixes the test failures
  now. Risk: until then the cleanup does nothing for anyone on 1.100.
- **Option 2: include it in GM-771.** Risk: doubles the task and its review
  for a problem not yet shown to exist in the new layout.

## 6. Reproduction (cargo 1.100.0, MacPorts)

Command (one script, background): `CARGO_TARGET_DIR=<wt>/target-1100
RUSTC=/opt/local/bin/rustc /opt/local/bin/cargo build --workspace`, then
`cargo nextest run` with one filter each. Build: `real 248.87 user 365.99
sys 70.38`, load average 68.8 at start (sccache warm for registry crates).

- T1 `-p g-mesh --lib -E 'test(/a_language_that_always_fails_is_walked_at_most_three_times/)'`:
  **FAIL** at `core-index/src/test_plugin.rs:709`:
  `.../target-1100/debug/build/g-mesh/bbbe5b5dbd495db7/out/g-mesh-fake-plugin does not exist - run cargo build --workspace before core's tests`
  (the binary exists at `target-1100/debug/g-mesh-fake-plugin`).
- T2 `-p g-mesh --test it -E 'test(/^daemon_plugin_bin_dir::/)'`: PASS (uses
  `CARGO_BIN_EXE_g-mesh` = `target-1100/debug/g-mesh`).
- T3 `-p g-mesh-plugin-sdk --test toy_conformance -E 'test(/the_toy_plugin_passes_every_conformance_check/)'`:
  **FAIL** at `plugins/sdk/tests/toy_conformance.rs:78`: "could not find the
  `g-mesh` binary".
- T4 `-p g-mesh --test it -E 'test(/^orphaned_daemon::a_daemon_whose_own_executable_is_deleted_stops_itself$/)'`:
  **FAIL** at `core/tests/it/orphaned_daemon.rs:498`: "failed to copy
  .../build/g-mesh/ce921dd419dc4aba/out/g-mesh-plugin-typescript".
- `scripts/prune-stale-objects.sh --dry-run` on that target: "no
  .../debug/deps, nothing to do", exit 0.

The `target-1100/` directory is left in the worktree for the verify slice's
end-to-end check (untracked; delete with the worktree).
