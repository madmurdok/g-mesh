# GM-714: split the plugin host (R-33)

Status: design (GM-714/S1). No code is changed yet.
Base: `release-4.45.0` at `59f1dca2` (GM-796's testkit included).

## Words used in this note

- **Plugin**: a separate program, one per language (TypeScript, Rust, Python,
  Go, GDScript), that parses that language's files for the daemon.
- **Plugin host**: the daemon code that starts, routes to, watches and stops
  plugins. Today it is four files in `core/src/daemon/`.
- **Routing**: deciding which plugin a changed file belongs to (by
  extension, by a "watch file" such as `go.mod`, or not at all).
- **Supervision**: keeping one plugin alive: start it lazily, put it to sleep
  when idle, restart it after a crash, suspend it when it uses too much memory.
- **Reconcile**: bringing the index back in line with the disk after the
  daemon was not watching (at start, after a watcher overflow, after a
  `.gitignore` edit): compare file times with the index and re-send what
  changed.
- **testkit**: `core/src/testkit.rs`, the one file through which core's
  integration tests reach daemon internals (GM-796). A move inside core
  changes a line there, not N tests.

## 1. Current shape

| File | Lines | What it holds |
|---|---|---|
| `daemon/registry.rs` | 2070 (+2339 tests) | `PluginRegistry`: one struct, one impl of ~1580 lines and 57 methods. Routing, spawning, dispatch of file changes, the failed-language set, the `.gitignore` gate and the whole reconcile. |
| `daemon/plugin.rs` | 1446 (+652 tests) | `PluginProcess`: one running plugin process and its JSON-RPC round trips. |
| `daemon/lifecycle.rs` | 1086 (+1090 tests) | Two unrelated things: `PluginSupervisor` (one language's plugin: sleep, wake, crash relaunch, memory limit; lines ~134-749) and the daemon's own lifecycle (`CoreActivity`, `orphan_check`, `supervise`, `purge_state_dir`; lines ~752-1086). |
| `daemon/memory.rs` | 578 (tests inline) | Measuring a plugin's process tree (RSS), used only by the supervisor's memory limit. |

What hurts:

- **Three jobs in one impl.** A change to reconcile (for example the
  `.gitignore` deferral of GM-508) edits the same file and impl as spawning
  and routing. A reviewer cannot tell from the file which of the 57 methods a
  change can affect.
- **Routing cannot be tested alone.** `language_for`, `watch_languages`,
  `path_coverage` are methods on the registry, so every routing test builds a
  whole registry (embedding pipeline, state directory, supervisor map). The
  routing data itself is fixed for the daemon's life: the discovered plugin
  manifests are read once at start and never again (ADR 0005, and the
  `discovered` field's own doc comment).
- **`lifecycle.rs` mixes the plugin supervisor with the daemon's own exit
  logic**, so "plugin lifecycle" is spread over four files and one of them is
  half about something else.

## 2. Step (a): pure file moves

New directory `core/src/daemon/plugin_host/`. No function body changes, no
signature changes, no renames of items.

### File mapping

| From | To | How |
|---|---|---|
| `daemon/plugin.rs` | `plugin_host/process.rs` | `git mv` |
| `daemon/plugin/tests.rs` | `plugin_host/process/tests.rs` | `git mv` |
| `daemon/registry.rs` | `plugin_host/registry.rs` | `git mv` |
| `daemon/registry/tests.rs` | `plugin_host/registry/tests.rs` | `git mv` |
| `daemon/memory.rs` | `plugin_host/memory.rs` | `git mv` |
| `daemon/lifecycle.rs` lines ~134-749 (`DirtyQueue`, `SupervisedPlugin`, `PluginSupervisor`, `AwakeHold`, `impl PluginSupervisor`) and line 74 (`PLUGIN_EXIT_GRACE`) | `plugin_host/supervisor.rs` | cut and paste |
| `daemon/lifecycle/tests.rs` lines 15-220, 314-334, 607-1006 (supervisor tests and their helpers `scripted_sampler`, `supervisor_with_limit`, `supervisor_with_idle_timeout`, `wait_until_idle_past`) | `plugin_host/supervisor/tests.rs` | cut and paste |
| — | `plugin_host/mod.rs` | new, ~25 lines |

Stays in `daemon/lifecycle.rs`: `IdleTimeouts` and its constants
(`DEFAULT_*_IDLE`, `*_ENV`, `MIN_TICK`, `MAX_TICK`), because they configure
`supervise`, the daemon's loop, and the plugin side only receives
`Option<Duration>`; `CoreActivity`, `ConnectionGuard`, `Orphaned`,
`orphan_check`, `supervise`, `Exit`, `purge_state_dir` and their tests (lines
221-313, 335-606, 1007-1090 of the tests file).

`lifecycle.rs`'s module doc (lines 1-23) is split between the two files.

### Re-export plan (choice)

**Callers are updated; no compatibility aliases in `daemon/mod.rs`.**
`plugin_host/mod.rs` declares the four modules `pub(crate)` and re-exports
what the rest of the daemon uses:

```rust
pub(crate) mod memory;
pub(crate) mod process;
pub(crate) mod registry;
pub(crate) mod supervisor;

pub(crate) use process::{PluginProcess, RoundTripTimeouts, BUNDLED_LANGUAGE};
pub(crate) use registry::PluginRegistry;
pub(crate) use supervisor::{AwakeHold, PluginSupervisor, PLUGIN_EXIT_GRACE};
```

Callers write `crate::daemon::plugin_host::PluginRegistry`. Why:

- An alias such as `pub(crate) use plugin_host::registry;` in `daemon/mod.rs`
  would make the diff smaller (no caller edits) but leave two names for one
  module forever, and the next move would have to keep both.
- With the façade, a later move *inside* `plugin_host` (step c, or a future
  split) changes `plugin_host/mod.rs` for the daemon and `testkit.rs` for the
  tests, and no caller. That is R-33's goal stated for production code.
- All of core's modules are `pub(crate)` since GM-796, so no public API
  changes; nothing outside the crate can see `daemon::registry` today.

Items used by one or two callers by their full path (the
`missing_*_binary_hint` functions in `process.rs`, `discovered_fingerprint`)
are reached as `plugin_host::process::…`; they are not added to the façade.

### testkit lines that change (`core/src/testkit.rs` 18-21)

```rust
pub use crate::daemon::lifecycle::{CORE_IDLE_ENV, LIFELINE_PID_ENV, PLUGIN_IDLE_ENV};
pub use crate::daemon::plugin_host::memory::process_tree_sample;
pub use crate::daemon::plugin_host::process::{fingerprint, PluginProcess, BUNDLED_LANGUAGE};
pub use crate::daemon::plugin_host::registry::{indexer_version, PluginRegistry};
pub use crate::daemon::plugin_host::supervisor::PluginSupervisor;
```

The names tests see (`g_mesh::testkit::daemon::PluginRegistry` etc.) stay the
same, so no file under `core/tests/` changes.

### Outside Rust: test names change

Moving a module renames its lib tests (`daemon::registry::tests::x` becomes
`daemon::plugin_host::registry::tests::x`). Three places name them:

- `scripts/test-plugin-spawns.txt` rows 116-117:
  `lib:daemon::plugin::tests` -> `lib:daemon::plugin_host::process::tests`,
  `lib:daemon::registry::tests` -> `lib:daemon::plugin_host::registry::tests`
  (keep the file's sort by module name). A stale row would let
  `test-select.sh --narrow` skip these tests for a plugin-only diff.
- `.config/nextest.toml:174` and `scripts/test-local.sh:45`: the isolated
  test `two_languages_spawn_at_the_same_time_rather_than_one_after_the_other`
  gets the new path.
- The section `core-daemon` filters `test(/^daemon::/)`, so it still covers
  everything; no section change.

Lifecycle tests have no spawn-map row (they use the fake plugin only), so
the supervisor test move adds none.

## 3. Step (b): an immutable `LanguageRouter`

### Is "immutable" honest?

Yes, for the routing data. The router is built once from the discovered
plugin manifests, and the daemon never re-reads them: a plugin install takes
effect on the next daemon start (ADR 0005, `plugin-modularity.md`). The
"reload" in `reload_and_reconcile` reloads `.gitignore` rules, not plugins.
So no rebuild or atomic swap is needed today.

Three pieces of routing-related state *are* mutable and stay out of the
router, in the registry:

| State | Why mutable | Where it stays |
|---|---|---|
| `failed_languages` | A failed bulk walk adds a language; a successful retry removes it (ADR 0021). | registry field, methods unchanged |
| `unroutable` | "Already logged this extension" set, so a log line appears once. | registry field |
| `deferred_unignores` | Files a big `.gitignore` edit would add, held back. | registry field, used by reconcile (step c) |

Router methods that today consult the failed set take it as a parameter
(`is_failed: impl Fn(&str) -> bool`) rather than owning it. The router then
depends on nothing mutable and is testable with a closure, and the registry
keeps one lock for the set, as now.

If plugins ever become hot-reloadable, the honest boundary is "router rebuilt
on reload and swapped as a whole" (an `ArcSwap<LanguageRouter>` field). That
is out of scope; the note only records that the type allows it.

### Data

```rust
// plugin_host/router.rs
pub(crate) struct LanguageRouter {
    project_root: PathBuf,         // canonicalized; same value the registry holds
    discovered: DiscoveredPlugins, // moved out of PluginRegistry
}
```

`PluginRegistry::new` keeps its signature and builds the router inside. The
registry keeps its own `project_root` copy (used by spawning and reconcile);
both are set from the same argument in `new` and never written again.

### API (all `pub(crate)`, all `&self`, no locks, no index access)

| Method | Moved from | Note |
|---|---|---|
| `new(project_root, discovered)` | — | |
| `language_for(path) -> Option<&str>` | `PluginRegistry::language_for` | extension routing |
| `indexing_language(path) -> Option<&str>` | the `discovered.indexing_language(path, self.real_relative(path))` pairs in `path_coverage`, `announce_created`, `file_changed` | resolves a symlinked path against the root (reads the file system, as today) |
| `indexing_language_of(relative, real) -> Option<&str>` | `discovered.indexing_language(..)` in `gitignore_changed`, `reconcile_counted` | pure; the walker already knows `real` |
| `excluded_by_every_language()` | `discovered.excluded_by_every_language()` in 4 reconcile methods | |
| `workspace_language_matches(path) -> Vec<String>` | same name | watch-file globs |
| `watch_languages(path, stored: Vec<String>, is_failed) -> Vec<String>` | the pure half of `PluginRegistry::watch_languages` | the registry keeps the index read (`schema::watch_path_languages`) and passes `stored` in |
| `coverage(path, is_failed) -> Option<PathCoverage>` | body of `PluginRegistry::path_coverage` | |
| `manifest(language) -> Option<&PluginManifest>` | `discovered.manifests.get` in `get_or_spawn`, `watch_languages` | |
| `has_manifest`, `entry_points`, `receiver_call_capabilities`, `missing_languages`, `manifests`, `wants_semantic_prepare`, `semantic_pass_languages` | same names | manifest queries |
| `discovered_languages() -> String` | same name (private) | error text of `get_or_spawn` |
| `discovered() -> &DiscoveredPlugins` | — | for `crate::languages::absent_for_path`/`missing`, only if a caller still needs the raw value |
| free fns `real_relative(root, path)`, `file_name_of(path)` | registry private helpers | |

The registry gains `pub(crate) fn router(&self) -> &LanguageRouter`.

### What stays on the registry, and why

- `watch_languages(conn, path)`: reads the index, then calls the router.
  Kept because `route_settled_path`, `announce_created`,
  `reconcile_watch_files_with_seed` and 10 tests call it with `conn`.
- `path_coverage(path)`: one line, `self.router.coverage(path, |l|
  self.is_failed_language(l))`. Kept because `mcp_host.rs` and the
  controls written in `core/tests/it/absent_language_field.rs` name it.
- `set_failed_languages`, `seed_failed_languages`, `clear_failed_language`,
  `is_failed_language`: unchanged; controls in
  `core/tests/it/one_plugin_binary_missing.rs` name them.
- Dispatch (`file_changed`, `route_settled_path`, `announce_created`,
  `get_or_spawn`): the router decides the language, the registry acts on it.
- `unroutable_notice`: mutable set.

### Call sites to change

Pure manifest queries move to `registry.router().x()` and are removed from
the registry (choice: one owner per question; a delegating copy would keep
the 57-method surface):

| Call | Sites |
|---|---|
| `has_manifest` | `config_reindex.rs:254`; registry `gitignore_changed` |
| `entry_points`, `receiver_call_capabilities`, `missing_languages`, `manifests` | `mcp_host.rs:51,55,59,63` |
| `wants_semantic_prepare` | `semantic.rs:478` |
| `semantic_pass_languages` | `semantic.rs:417,792`, `workspace_reindex.rs:307,443`; registry `reconcile_counted` |
| `language_for` | registry `file_changed`, `reconcile_counted`, `ensure_fresh_with`; `registry/tests.rs:296-299,757` |
| `workspace_language_matches` | registry `watch_languages`; `registry/tests.rs:850-902` (9 asserts) |
| `self.discovered.*` inside the registry | lines 608-613, 637, 710-712, 733, 795, 802, 808, 816, 833, 902, 982, 1044, 1177, 1180, 1319, 1477, 1491, 1667, 1819 |
| `real_relative` | registry `path_coverage`, `announce_created`, `file_changed` |

The `McpHost` trait (crate `g-mesh-mcp`) is implemented by `mcp_host.rs`
and does not change; only that file's bodies do.

Tests that are about routing alone move to `plugin_host/router/tests.rs` and
build a `DiscoveredPlugins` literal (its fields are public) or reuse
`discovery_over`: `routing_resolves_an_extension_to_its_language_and_ignores_case`,
`entry_points_unions_…`, `file_name_of_returns_the_final_path_segment`,
`under_excluded_dir_…` (2), `workspace_language_matches_…` (4),
`a_manifest_with_no_watch_files_never_matches_…`. Tests that go through
dispatch or the index stay where they are.

### ADR

Propose ADR 0051, "The language router is immutable for a daemon run;
routing exclusions stay in the registry": the router holds only what
discovery produced, mutable exclusions (failed languages, deferred
unignores) are passed in, and hot reload would swap a whole router. One
link to it from `router.rs`'s module doc.

## 4. Step (c): reconcile into `plugin_host/reconcile.rs`

### Choice: a second `impl PluginRegistry` block in a sibling file

Not free functions over a narrower interface. Reasons:

- The narrow interface would be nearly the whole registry. `reconcile_counted`
  alone uses `route_settled_path`, `announce_created`, `ensure_fresh_with`,
  `semantic_pass_languages`, `is_semantic_suspended`, `watch_languages`,
  `workspace_file_changed`, the router, `project_root` and
  `deferred_unignores`; `owed_semantic_file_passes` adds `get_or_spawn`
  and `embedding`. A trait with ~13 methods and one implementation buys
  no decoupling now.
- Free functions change every call: 7 in `watch_loop.rs`, 1 in
  `workspace_reindex.rs`, ~45 in tests. The task requires no API change.
- A test seam for reconcile belongs to R-34 (GM-797, tests on the fake
  plugin), which can introduce a trait if it needs one.

Rejected also: reconcile into `ingest` (A-opus in the review): it would make
`ingest` depend on the plugin host; the review itself picked the file split.

Rejected: `plugin_host/registry/reconcile.rs` as a child module of
`registry` (it would see private fields without widening them). The task
names `plugin_host/reconcile.rs`, and the child form needs a `#[path]`
attribute or a deeper directory for no gain.

### Visibility this needs

A private method in `reconcile.rs` is visible only inside `reconcile.rs`, and
private fields of `PluginRegistry` are visible only inside `registry.rs`. So:

- Fields used by reconcile become `pub(super)`: `project_root`, `router`,
  `embedding`, `deferred_unignores`. `pub(super)` here means "inside
  `plugin_host` only"; the invariant goes in the struct doc: only
  `plugin_host` modules touch these fields.
- Registry methods called by reconcile become `pub(super)`:
  `reindex_workspace`, `ensure_fresh_with`.
- Reconcile methods called by the registry or its tests become `pub(super)`:
  `predates_unignore`, `defer_unignores`, `is_deferred_unignore`, plus a new
  `forget_deferred(language, file)` that replaces `file_changed`'s direct
  `self.deferred_unignores.lock()` (lines ~1049-1051).
- Helpers the registry tests call by name (`gitignore_edit_time`,
  `filetime_to_system_time`) become `pub(super)` and are imported by
  `registry/tests.rs` (its `use super::*` no longer reaches them).

### What moves (registry.rs line numbers at `59f1dca2`, each with its doc comment)

Free items: `GITIGNORE_REINDEX_GUARD` 117, `gitignore_edit_time` 123-139,
`windows_change_time` 145-171, `filetime_to_system_time` 177-185 (keeps
`#[cfg(any(windows, test))]`), `gitignore_subtrees` 191-203,
`indexed_files_under` 207-221, `ReconcileMode` 226-235, `ReconcileScope`
240-250.

Methods: `clear_deferred_unignores` 539-541, `is_deferred_unignore` 544-546,
`gitignore_changed` 1164-1237, `predates_unignore` 1246-1260,
`defer_unignores` 1266-1284, `recheck_gitignores_since_index` 1292-1312,
`gitignores_newer_than` 1318-1332, `rescan_subtrees` 1346-1354,
`starvation_sweep` 1364-1371, `reload_and_reconcile` 1373-1387,
`reconcile_since_index` 1434-1441, `reconcile_counted` 1445-1617,
`retire_file` 1627-1633, `reconcile_watch_files_with_seed` 1655-1709,
`owed_semantic_file_passes` 1722-1769.

The `.gitignore` gate goes with reconcile: `reload_and_reconcile` runs it
before every reconcile, the start runs `recheck_gitignores_since_index`
before its reconcile, and both share `deferred_unignores`. About 760 lines.
A further split (`gitignore_gate.rs`) is possible later and is not proposed.

`plugin_host/mod.rs` adds `pub(crate) use reconcile::{ReconcileMode,
ReconcileScope, GITIGNORE_REINDEX_GUARD};`; `watch_loop.rs:10`
(`registry::{self, …}`) and `daemon/tests.rs:1342`
(`registry::GITIGNORE_REINDEX_GUARD`) switch to the façade.

Tests stay in `registry/tests.rs` (lines ~1319-2339 are reconcile tests).
Moving them to `reconcile/tests.rs` means also sharing ~10 fixture
helpers; left to a follow-up so the diff stays a move.

What remains in `registry.rs`: the struct, `new`, accessors, the failed set,
`path_coverage`, `watch_languages`, spawning (`SupervisorSlot`,
`SpawnInProgress`, `SpawnReservation`, `get_or_spawn`), dispatch,
`run_owed_*`, `reindex_workspace`, `unroutable_notice`, `pid_file_for`, the
all-supervisor operations, `ensure_fresh`. About 1150 lines, ~32 methods.

## 5. Edit map

### Step (a)

| File | Change |
|---|---|
| `core/src/daemon/mod.rs` 9, 11, 13, 14 | drop `pub mod lifecycle/memory/plugin/registry` lines for the moved ones (keep `lifecycle`); add `pub(crate) mod plugin_host;`; 29-30 imports via façade |
| `core/src/daemon/plugin_host/mod.rs` | new: module doc (what the plugin host is, lock order pointer to `registry.rs`), `mod` lines, re-exports |
| `plugin_host/process.rs`, `registry.rs`, `memory.rs` (+ tests dirs) | `git mv`; inside, `crate::daemon::{plugin, lifecycle::PluginSupervisor, memory}` imports point to siblings (`registry.rs:97`, `lifecycle.rs:37,301,631,902`) |
| `plugin_host/supervisor.rs` | new from `lifecycle.rs` ~134-749 and 74; imports it needs from `lifecycle.rs` top (24-44) |
| `plugin_host/supervisor/tests.rs` | new from `lifecycle/tests.rs` 15-220, 314-334, 607-1006, with `use super::*; use crate::test_plugin; use crate::plugin_manifest::read_manifest;` |
| `daemon/lifecycle.rs`, `lifecycle/tests.rs` | remove the moved ranges; `supervise` (902) takes `&plugin_host::PluginRegistry` |
| callers' `use` lines | `config_reindex.rs:46-49`, `semantic.rs:154-156,966-968`, `workspace_reindex.rs:86-88`, `startup.rs:18`, `front.rs:29`, `activation.rs:46`, `mcp_host.rs:11`, `watch_loop.rs:10`, `build_stamp.rs:88`, `bulk_index.rs` (`plugin::missing_plugin_binary_hint`, 326), `failed_language_tests.rs:123,148,200`, `cli/plugin_check/mod.rs:53`, `cli/plugin_check/session.rs:74,411,1598`, `cli/status/tests.rs:1180`, `daemon/tests.rs` (`registry` import), `registry/tests.rs:266`, `lifecycle/tests.rs:97-99,198,1008` |
| `core/src/testkit.rs` 18-21 | as in section 2 |
| `scripts/test-plugin-spawns.txt` 116-117, `.config/nextest.toml` 174, `scripts/test-local.sh` 45 | new test paths |
| Doc comments naming `daemon::registry::…` paths | `core-index/src/test_plugin.rs:159`, `core-index/src/graph/queries.rs:340`, `plugin.rs:1087`: update the path text only |

The compiler finds any `use` line this list misses; the list is the expected
set, not a substitute for building.

### Step (b)

| File | Change |
|---|---|
| `plugin_host/router.rs` (new) | `LanguageRouter` and the methods in section 3; bodies moved from registry 607-614 (coverage part), 620-626, 636-638, 673-688, 699-722 (pure part), 732-734, 764-774, 794-834, 1818-1825, 2065-2067 |
| `plugin_host/router/tests.rs` (new) | moved routing tests + new ones (section 6) |
| `plugin_host/registry.rs` | field `discovered` -> `router`; `new` builds it; `router()` accessor; `path_coverage`/`watch_languages` delegate; `get_or_spawn` 902-906, `announce_created` 982, `file_changed` 1032-1046, reconcile methods' `self.discovered` uses -> router |
| `plugin_host/mod.rs` | `pub(crate) mod router; pub(crate) use router::LanguageRouter;` |
| `mcp_host.rs` 51-63, `semantic.rs` 417/478/792, `workspace_reindex.rs` 307/443, `config_reindex.rs` 254 | `registry.router().x()` |
| `registry/tests.rs` | the routing tests leave; remaining `language_for`/`workspace_language_matches` calls go through `router()` |

Read before editing: `PluginRegistry` struct (407-479), `new` (514-535),
`path_coverage`, `real_relative`, `watch_languages`, `get_or_spawn`,
`file_changed`, `announce_created`; `DiscoveredPlugins` and
`indexing_language` in `core-index/src/plugin_manifest.rs` (~639-710);
`crate::languages::{absent_for_path, missing}`.

### Step (c)

| File | Change |
|---|---|
| `plugin_host/reconcile.rs` (new) | module doc; the free items and methods listed in section 4, unchanged bodies; `forget_deferred` |
| `plugin_host/registry.rs` | remove them; fields/methods to `pub(super)` as listed; `file_changed` calls `forget_deferred`; imports trimmed |
| `plugin_host/mod.rs` | `mod reconcile;` + re-exports |
| `watch_loop.rs` 10, 123-134; `daemon/tests.rs` 1342 | import `ReconcileMode`, `ReconcileScope`, `GITIGNORE_REINDEX_GUARD` from the façade |
| `registry/tests.rs` 1-9 | import the `pub(super)` helpers from `super::super::reconcile` |

Read before editing: `reconcile_counted` (1445-1617) and
`gitignore_changed` (1164-1237) whole; the field docs of
`deferred_unignores` (466-477); `watch_loop.rs` 110-160 and 320-390.

## 6. What the tests slice pins, and what verify controls

Steps (a) and (c) move code without changing it. Their check is "builds, the
suite passes, the spawn map has no stale row"; a revert control does not
apply to a move. Step (b) changes structure and needs:

1. **The router works without a registry.** New tests in
   `router/tests.rs` build a `LanguageRouter` from a `DiscoveredPlugins`
   literal, with no `PluginRegistry`, no `IndexStore`, no plugin process:
   - extension routing, case-insensitive; unknown and extensionless paths;
   - `watch_languages(path, stored, is_failed)`: a stored language is
     dropped when under its `exclude_dirs`, when it is the path's own
     extension language, when it has no manifest, or when `is_failed` says
     so; static and stored results merge sorted, without repeats;
   - `coverage`: absent language, failed language (via the closure),
     covered path, path under `exclude_dirs`;
   - `indexing_language` resolves a symlink to its real path (tempdir);
   - `discovered_languages` is `"none"` for an empty discovery.
2. **Routing outcomes unchanged.** The existing registry tests that route
   through dispatch keep passing with no change to their assertions:
   `route_settled_path_falls_back_…`, `file_changed_does_not_route_…`,
   `a_failed_languages_changed_file_is_not_routed`,
   `a_failed_languages_workspace_file_triggers_no_reindex`,
   `watch_languages_adds_stored_rows_…`, the five `path_coverage` tests,
   `a_stored_watch_path_matches_a_save_by_the_volumes_case_rules`.

Verify controls (code reverts, one per behaviour), all in the `g-mesh` lib
binary, so one build: (i) drop the `is_failed` filter in
`LanguageRouter::watch_languages` -> the router test and
`watch_languages_adds_stored_rows_…` fail; (ii) make `coverage` ignore
`is_failed` -> the router coverage test and
`a_discovered_language_in_the_failed_set_is_failed` fail; (iii) drop the
`exclude_dirs` filter in `workspace_language_matches` -> the moved
`…excludes_a_path_under_the_manifests_own_exclude_dirs` fails; (iv) make
`file_changed` skip `forget_deferred` (step c) ->
`a_routed_change_of_a_deferred_file_indexes_it_and_forgets_only_it` fails.

Verify also runs `scripts/test-local.sh --base release-4.45.0` (section
`core-daemon` and whatever `test-select.sh` picks for the touched files) and
`scripts/test-plugin-spawns.sh check` if it runs locally in reasonable time;
otherwise CI's run covers it at batch end.

## 7. Risks and size

- **Lock order.** `supervisors` is the daemon's outermost lock (module doc of
  `registry.rs`, order in `storage::index_store`). Nothing here changes which
  locks are taken or in what order. The router has no lock. The `is_failed`
  closure takes the `failed_languages` mutex for one lookup, as
  `is_failed_language` does now; it must not be called while holding the
  index connection, which is already true (`watch_languages` reads the
  index first, then filters).
- **Sharing.** The registry is one `Arc<PluginRegistry>`; the router lives by
  value inside it, so it is shared the same way and needs no `Arc` of its
  own. No async code is involved: the plugin host uses threads and
  `std::sync::Mutex`.
- **Visibility widening (c).** Four fields and a few methods become
  `pub(super)`. The boundary is `plugin_host`, smaller than today's
  `pub(crate)` methods; the risk is that `plugin_host` modules start
  reaching into each other's state. The struct doc states the rule.
- **Intra-doc links.** Doc comments link with `[`x`](Self::x)` and to free
  items such as `GITIGNORE_REINDEX_GUARD`. Links to methods still resolve
  (same type); links to moved free items or moved modules break silently
  unless `cargo doc` runs with `-D warnings`. Implement slices run
  `cargo doc -p g-mesh --no-deps` once and fix broken links.
- **`#[cfg(test)]` items.** `set_round_trip_timeouts` on `PluginProcess`
  (`plugin.rs:594`) and on `PluginSupervisor` (`lifecycle.rs:300`) are used
  by `semantic.rs` and `lifecycle/tests.rs` by full path; both paths change
  in (a). `filetime_to_system_time` keeps its `#[cfg(any(windows, test))]`.
  The fake plugin (`core-index/src/test_plugin.rs`) is another crate and is
  untouched apart from one doc comment.
- **Hidden callers.** g-mesh's Rust index had no semantic tier here, so
  calls like `registry.x()` from other files had no edges; they were found
  by grep (appendix). The compiler is the final check.
- **Spawn map / isolated test names (a).** Missed renames do not fail the
  build; they make `--narrow` selection skip tests, or un-isolate a flaky
  test. Listed explicitly in the edit map.
- **Comment rule.** Moved files keep their comments unchanged in (a) so the
  rename diff stays readable (`git diff -M --color-moved`). Steps (b)/(c)
  clean the history in comments of the functions they edit, per
  `CLAUDE.md`. The new `plugin_host/mod.rs`, `router.rs`, `reconcile.rs`
  module docs carry no history.

| Step | Moved lines | Hand-written lines | Files touched |
|---|---|---|---|
| (a) | ~4100 renamed with `git mv` (shows as rename); ~1250 cut from `lifecycle.rs` + tests (shows as delete/add) | ~60 (`use` lines, façade, testkit, 4 script/config lines) | ~25 |
| (b) | ~200 (routing methods + ~120 test lines) | ~250 (router type, new tests ~150, call sites ~20) | ~8 |
| (c) | ~760 | ~40 (visibility, `forget_deferred`, imports) | ~5 |

Order: (a), (b), (c) as separate commits on one branch, each building and
passing on its own; (b) and (c) touch the same `registry.rs`, so they are
not parallel.

## Appendix: cross-file answers and how they were obtained

g-mesh has no `select_project` in this session; its server indexes the main
checkout, which is at the same commit (`59f1dca2`) with no source changes,
so its answers hold for this worktree. Every Rust answer carried
`provenance.semanticTier: "absent"`: calls through a variable receiver
(`registry.x()`) from other files have no edge yet. That is the one gap the
server says to fill with grep, so callers outside `registry.rs` come from
grep.

**`find_callers`** (g-mesh, edges inside `registry.rs`):

- `PluginRegistry::language_for`: `file_changed`, `reconcile_counted`,
  `ensure_fresh_with`.
- `PluginRegistry::workspace_language_matches`: `watch_languages`.
- `PluginRegistry::watch_languages`: `route_settled_path`,
  `announce_created`, `reconcile_watch_files_with_seed`.
- `PluginRegistry::is_failed_language`: `path_coverage`, `watch_languages`,
  `route_settled_path`, `announce_created`, `file_changed`,
  `gitignore_changed`, `reconcile_watch_files_with_seed`,
  `owed_semantic_file_passes`, `ensure_fresh_with`.
- `PluginRegistry::path_coverage`: no edges; `untypedReceiverCalls` 3 in
  `core-mcp/src/lib.rs` (2, the `McpHost` trait method of the same name)
  and `core/src/daemon/mcp_host.rs` (1, the real caller).

**grep** for receiver calls outside `registry.rs` (code lines, comments
excluded):

- `has_manifest`: `config_reindex.rs:254`. `entry_points`,
  `receiver_call_capabilities`, `missing_languages`, `manifests`,
  `path_coverage`: `mcp_host.rs:51-72`. `wants_semantic_prepare`:
  `semantic.rs:478`. `semantic_pass_languages`: `semantic.rs:417,792`,
  `workspace_reindex.rs:307,443`.
- `set_failed_languages`: `activation.rs:327`, `workspace_reindex.rs:2431`,
  `daemon/tests.rs:863`, 15 in `registry/tests.rs`.
  `seed_failed_languages`: `startup.rs:362`, `activation/tests.rs:153`,
  2 in `registry/tests.rs`. `clear_failed_language`:
  `workspace_reindex.rs:364`. `is_failed_language`: `activation/tests.rs`,
  `workspace_reindex.rs` tests, `registry/tests.rs`.
- `gitignore_changed`: `watch_loop.rs:329`, `config_reindex/tests.rs:853`,
  24 in `registry/tests.rs`. `recheck_gitignores_since_index`:
  `watch_loop.rs:116,120`. `rescan_subtrees`: `watch_loop.rs:334`.
  `starvation_sweep`: `watch_loop.rs:388`. `reconcile_since_index`:
  `watch_loop.rs:121,131`. `reconcile_watch_files_with_seed`:
  `watch_loop.rs:140`. `owed_semantic_file_passes`: `watch_loop.rs:153`.
  `clear_deferred_unignores`: `workspace_reindex.rs:231`.
  `ReconcileMode`/`ReconcileScope`: `watch_loop.rs:123-134`.
  `GITIGNORE_REINDEX_GUARD`: `daemon/tests.rs:1342`.
  `predates_unignore`, `defer_unignores`, `gitignores_newer_than`:
  `registry/tests.rs` only. `reload_and_reconcile`, `reconcile_counted`,
  `retire_file`, `is_deferred_unignore`: inside `registry.rs` only.
- `core/tests/` calls on the registry types: `PluginRegistry::new`,
  `announce_created`, `ensure_fresh`, `replay_pending`,
  `route_settled_path`, `sleep_all_now`, `PluginSupervisor::start`,
  `PluginProcess::spawn`; none of these change.

**`find_references`** (g-mesh, per file):

- `PluginRegistry` (37): `workspace_reindex.rs` 7, `semantic.rs` 6,
  `watch_loop.rs` 4, `config_reindex.rs` 3, `mcp_host.rs` 3, `registry.rs`
  3, `activation.rs` 2, `daemon/mod.rs` 2, `startup.rs` 2,
  `core/tests/it/typescript_registry/mod.rs` 2, `front.rs` 1,
  `lifecycle.rs` 1, `testkit.rs` 1.
- `PluginSupervisor` (27): `registry.rs` 11, `workspace_reindex.rs` 6,
  `lifecycle.rs` 4, `core/tests/it/plugin_memory_limit.rs` 3,
  `config_reindex.rs` 2, `testkit.rs` 1. (grep adds
  `cli/status/tests.rs:1180`.)
- `PluginProcess` (22): `lifecycle.rs` 5, `config_reindex.rs` 3,
  `core/tests/it/repeated_edits_through_a_warm_plugin.rs` 3, `plugin.rs` 2,
  `workspace_reindex.rs` 2, `core/tests/it/cross_crate_reexport_callers.rs`
  2, `core/tests/it/incremental_matches_full_reindex.rs` 2, `semantic.rs` 1,
  `testkit.rs` 1, `core/tests/it/plugin_crash_recovery.rs` 1.
- `process_tree_sample`: `core/tests/it/plugin_memory_limit.rs` 3,
  `memory.rs` 1, `testkit.rs` 1. `ProcessTreeSample`: `memory.rs` only.
  `process_tree_rss_mb`: `lifecycle.rs` only.

**`get_dependencies` (Incoming, depth 1)** (g-mesh; anchored on the module,
as the tool explained):

- `daemon::registry`: `semantic.rs`, `workspace_reindex.rs`, `daemon/mod.rs`,
  `activation.rs`, `lifecycle.rs`, `watch_loop.rs`, `front.rs`,
  `startup.rs`, `mcp_host.rs`, `registry/tests.rs`, `lifecycle/tests.rs`,
  `config_reindex.rs`, `testkit.rs`.
- `daemon::plugin`: `semantic.rs`, `workspace_reindex.rs`, `build_stamp.rs`,
  `lifecycle.rs`, `plugin/tests.rs`, `cli/plugin_check/session.rs`,
  `registry/tests.rs`, `cli/plugin_check/mod.rs`, `lifecycle/tests.rs`,
  `failed_language_tests.rs`, `config_reindex.rs`, `bulk_index.rs`,
  `testkit.rs`.
- `daemon::lifecycle`: `semantic.rs`, `workspace_reindex.rs`,
  `daemon/mod.rs`, `activation.rs`, `front.rs`, `startup.rs`,
  `mcp_host.rs`, `lifecycle/tests.rs`, `config_reindex.rs`, `testkit.rs`,
  `cli/status/tests.rs`, `registry.rs`.
- `daemon::memory`: `lifecycle.rs`, `testkit.rs`.

Non-Rust references (grep): `scripts/test-plugin-spawns.txt:116-117`,
`.config/nextest.toml:174`, `scripts/test-local.sh:45`;
`scripts/test-sections.sh:133` (`core-daemon` = `test(/^daemon::/)`, still
covers the new paths).

## Owner decisions (2026-12-28)

1. Design: "Утверждаю (Recommended)".
2. ADR 0051: "Да, записать ADR 0051 (Recommended)". Written by the step (b)
   code slice, linked once from `router.rs`'s module doc.
3. Reconcile tests: "Позже, отдельно (Recommended)". They stay in
   `registry/tests.rs` in this task.
