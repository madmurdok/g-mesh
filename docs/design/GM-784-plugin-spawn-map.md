# GM-784: stale rows in the plugin spawn map

Status: diagnosis (GM-784/S1). Nothing in the map or the code is changed yet.

## Problem

`scripts/test-plugin-spawns.sh observe --write` rewrites 11 lines of
`scripts/test-plugin-spawns.txt`. `scripts/test-select.sh --narrow` reads that
map to decide which core tests to run for a diff under `plugins/<p>/`. A row
that lists fewer plugins than its tests start means a change to that plugin
alone skips those tests locally. Only full CI would still run them.

## Observation

The observer ran once, on branch `fix/GM-784-plugin-spawn-map` at `4baeb0c9`
(cargo 1.100.1, `--profile default`).

- Build plus core run: `real 1340.79`, `user 1314.42`, `sys 450.70`. Load average
  was 104 at the start and 139 at the end. The machine was shared and busy,
  but the process was computing the whole time, not waiting.
- 924 spawns were logged, all of them by core tests (0 without a nextest
  name, 0 by other binaries). nextest exited 0.
- The written map differs from the committed one in exactly the 11 lines the
  task reports: 11 insertions, 12 deletions. The map was restored afterwards.

The pure observation (`<target>/plugin-spawns/observed.txt`, before `--write`
merges in the existing rows) was also compared with the map, row by row.

## Verdict per differing line

| Line(s) | Change made by `--write` | Verdict |
|---|---|---|
| header lines 7-8 | the two-line `lib` description ("that spawn a plugin or read plugins/; `none` marks one that only reads plugin.toml") becomes the observer's one line ("only those that spawn a plugin") | **observer artifact.** The header is hard-coded in the observer (`scripts/test-plugin-spawns.sh:234-243`) and has fallen out of date. The map's text is the correct one: rule (c) of the map test asks for `none` rows for lib modules that only read `plugin.toml`. |
| `it:cli_log_role` | `typescript` becomes `typescript rust python go` | **stale.** See below. |
| 9 `lib:` rows (109-122) | same rows and the same plugins, sorted by module name | **observer artifact (ordering).** The observer sorts rows by (binary, module). The `lib:` rows were added by hand in the order they were added: `daemon::registry::tests`, `plugin_manifest::tests`, … `daemon::workspace_reindex`. No row's plugins change. |

### Why `it:cli_log_role` is stale

`core/tests/it/cli_log_role.rs` runs the real binary: `Command::new(BIN).arg("init")`,
with no `G_MESH_PLUGIN_ROOTS_OVERRIDE`. That makes discovery use the bundled
`plugins/` root, so all four plugins are found. Its module comment says "the
walk starts the bundled TypeScript plugin", and the row was written from that
comment by hand (`ad961c7a`, GM-710 S11). It was never observed.

The walk starts every plugin discovery finds, whatever files the project holds:

- `cli::init::init` (`core/src/cli/init.rs:161`) discovers with
  `plugin_manifest::discover(&plugin_manifest::default_roots())` and calls
  `bulk_index::run`.
- `bulk_index::run_with_progress` (`core/src/daemon/bulk_index.rs:138-185`)
  loops `for manifest in &manifests`, one `--bulk-index` process per
  discovered language (module doc: "Each discovered language's plugin is
  spawned … one process per language").

The log agrees. The only test of that module spawned `go`, `python` and
`rust` once each, and `typescript` twice. So if only `plugins/rust` changes, a
narrowed run skips `cli_log_role`, although its `init` runs the Rust plugin's
bulk walk.

### Why the map test did not catch it

`plugin_spawn_map.rs` reads files and looks for markers: a literal ending in a
plugin's extension, `plugins/<p>`, or `g-mesh-plugin-<p>`. The source of
`cli_log_role` holds only `"index.ts"`, which needs `typescript`. A test
starts every plugin through *discovery*, and nothing in the source names
those plugins, so the marker scan cannot see this kind of spawn.

### Rows that list more than was observed (not stale, no change)

21 `it:` rows list plugins this run did not see (for example `layout`,
`plugin_spawn_map`, `module_boundaries` → `rust`; `wedged_daemon`,
`protocol_conformance` → `typescript`; `go_plugin_fingerprint` → `rust go`).
The `lib:daemon::registry::tests` row (all four) was also not seen. These
rows are wider than needed. That is the safe direction: a narrowed run runs a
few tests more, and never skips one. Several are required by the marker rule
(`"main.rs"` is a rust marker), and `--write` deliberately keeps them. This
task leaves them alone.

## Fix

### 1. Regenerate the map

Run `observe --write`. The only change to what gets selected is
`it:cli_log_role` → `typescript rust python go`. The `lib:` rows end up
sorted. With fix 2 in place first, the header stays as it is.

### 2. Observer: keep the map's header

`scripts/test-plugin-spawns.sh`, the Python `if write:` block (lines 226-246).
When the map exists, keep its leading comment block (the lines before the
first row) and write the hard-coded header only when creating a new map. Then
the header text lives only in the map and cannot drift again. Update the
hard-coded text to match the map's current lines 7-8 as well, so a freshly
created map is correct too.

Row order stays as the observer writes it (`order()`, line 204: it, scripts,
lib, then module). The map is brought to that order once, by fix 1.

### 3. Map test: catch a stale row of this kind

Two new checks go in `core/tests/it/plugin_spawn_map.rs`, function
`violations` (line 284), after rule (c). Both only read files, so they run in
milliseconds in `core-it`, in CI and in every narrowed run that touches
`core/tests/it/`. Neither depends on timing or on what ran, so neither can be
flaky.

**(d) An unrestricted CLI walk needs every plugin.** If an `it` module's
source (comment lines removed, read with `module_source`) contains
`arg("init")` or `arg("reindex")`, and does not mention
`PLUGIN_ROOTS_OVERRIDE`, its row must list every plugin in `PLUGINS` that has
a `plugins/<p>/plugin.toml` in the tree. The error names the module, the
missing plugins and the reason ("runs `g-mesh init|reindex` with the bundled
plugin roots, which walks every discovered plugin").

Checked against today's tree, grepping `core/tests/it` for
`arg("init"|"reindex")`:

- Without the override: `cli_init`, `cli_reindex`,
  `incremental_embed_outside_lock`, `multi_project_front`,
  `namespace_import_after_init` and `superseded_collapsed_call` already list
  all four plugins. `cli_log_role` is the one row that fails.
- Exempt, because they set the override: `lazy_activation`,
  `named_glob_shadowing`, `one_plugin_binary_missing`, `walk_follows_symlinks`.
- `go_plugin_fingerprint`'s `git(repo, &["init", …])` does not match
  `arg("init")`, so it raises no false alarm.

The rule matches the exact spelling `arg("…")`. That is a known limit: a
future walk started through a helper or through `args([...])` would get past
it. The observer (option below) is the complete check.

**(e) Rows in observer order.** Rows must be sorted by (`it` < `scripts` <
`lib`, then module name), the observer's `order()`. A plugin list must follow
the `PLUGINS` order. Then `observe --write` changes nothing in a current map,
and any diff it produces is a real finding, not reordering. The error names
the first row that is out of place.

New scratch-tree cases (`Tree`, line 405 onward):

- `a_cli_walk_without_a_plugin_root_override_needs_every_plugin`: add module
  `probe` with `Command::new(BIN).arg("init")` and row `typescript`, in a tree
  with plugins typescript and rust. The problems mention `it:probe` and `rust`.
  The same source plus a `PLUGIN_ROOTS_OVERRIDE` mention has no problems.
- `rows_out_of_observer_order_are_named`: a map with `lib:` before `it:`, or
  two `it:` rows out of order. The problems name the row.

### Option for the owner: run the observer in full CI

Check (d) covers only the CLI-walk pattern found here. A spawn through a
common daemon helper would still be invisible to any file-reading rule. The
complete check is the observer in check mode (no `--write`). It fails only on
a spawn the map lacks. A row wider than observed is only a warning, so a test
that spawns only sometimes cannot make it fail by mistake. It costs one extra
core run with the wrappers installed (here 22 min on a busy laptop; the core
sections on one CI runner are probably 10-15 min). It cannot share the normal
test run, because the wrappers make tests that hash the plugin binaries
fail. A sensible place for it is one Linux job that runs only on the full
dispatch (batch end and release gate). It is not part of this edit map; S2
adds it only if the owner wants it.

## Edit map

| File | Where | Change |
|---|---|---|
| `scripts/test-plugin-spawns.sh` | Python block, `if write:` (226-246); `header` literal (234-243) | keep the existing map's leading comment block; hard-coded header only for a new map, its `lib` line updated to the map's lines 7-8 |
| `scripts/test-plugin-spawns.txt` | whole file | regenerated by `observe --write` (after the observer fix): `it:cli_log_role` all four plugins, `lib:` rows sorted |
| `core/tests/it/plugin_spawn_map.rs` | module doc (1-25) | describe rules (d) and (e) |
| `core/tests/it/plugin_spawn_map.rs` | `violations` (284-385) | add (d) and (e) after (c) |
| `core/tests/it/plugin_spawn_map.rs` | tests after `a_marker_in_a_directory_module_or_a_named_fixture_dir_counts` (518 onward) | the two scratch-tree cases above |
| `core/tests/scripts/test_plugin_spawns_script.rs` | new test next to `a_plugin_added_to_the_list_is_observed_and_rows_follow_the_list_order` (125) | `observe --write` on a map with a custom first comment line keeps that line |

To regenerate the map you do not need the full 22-minute run.
`observe --write` merges new spawns into the existing rows, so adding
` rust python go` to `it:cli_log_role` and sorting the `lib:` rows by hand
gives the same file. That file was checked here against this run's output
(`diff` showed only these lines). S2 may do it by hand. The verify slice
runs `observe` in check mode once, to confirm it reports no errors.

## Controls (each one reverts code, never the test)

1. Remove rule (d) from `violations` →
   `a_cli_walk_without_a_plugin_root_override_needs_every_plugin` fails. With
   (d) in place, the real map before regeneration also fails
   `the_spawn_map_matches_the_core_tests` on `it:cli_log_role`. That is a
   check done in the implement slice, not a control.
2. Remove rule (e) → `rows_out_of_observer_order_are_named` fails.
3. In the observer, restore the unconditional hard-coded header → the new
   script test (custom first comment line kept) fails.

Controls 1 and 2 are in one test binary (`--test it`); control 3 is in
`--test scripts`. They can be grouped into one build per binary.
