# GM-797: core-behaviour tests on the fake plugin

Status: design (GM-797/S1). Nothing in the code, the map or the scripts is
changed yet. Source: R-34 of the GM-704 review (`docs/review/4.30/README.md`).

## 1. Problem and measures

`scripts/test-plugin-spawns.txt` says which core tests start which real
plugin. `scripts/test-select.sh --narrow` turns a diff under `plugins/<p>/`
into `plugin-<p> core-spawns-<p>`, and `core-spawns-<p>` is "every map row
that lists `<p>`". Today 95 of the 115 rows list a plugin, and 68 of them
list typescript, so a TypeScript-only change still runs most of core's
integration suite.

Most of those rows are not about TypeScript at all. Two mechanisms put a
plugin in a row without the test caring about it:

- **The walk spawns every discovered plugin.** `daemon::bulk_index::run_with_progress`
  (`core/src/daemon/bulk_index.rs:139`) walks every manifest discovery found,
  one one-shot process each, whatever files the project holds. A test that
  starts a daemon or `g-mesh init` without `G_MESH_PLUGIN_ROOTS_OVERRIDE`
  therefore starts all five bundled plugins. That is why 44 rows read "all 5".
- **Static markers.** The map guard `core/tests/it/plugin_spawn_map.rs`
  rule (b) requires `<p>` in a row whenever the module's source holds a
  string literal ending in one of `<p>`'s extensions. `"seed.ts"` in
  `semantic_pass_trigger.rs`, which runs only the fake plugin, forces
  `typescript`; `"main.rs"` in `layout.rs` forces `rust`.

Measures used below:

- **spawn rows**: rows that list at least one plugin (95 now);
- **rows**: every row (115 now; one per `core/tests/it` module plus `lib:`
  rows, so it drops only when a module leaves core);
- **per-plugin rows**: rows listing `<p>` = the modules `core-spawns-<p>`
  runs;
- **sections reached**: the core sections (`core-it`, `core-daemon`, ...)
  whose binaries `core-spawns-<p>` selects tests from.

## 2. Classes

- **F - core behaviour, onto the fake plugin.** The subject is supervision,
  routing, reconcile, the daemon's lifecycle, the CLI or the MCP surface. The
  test gets a plugin root holding only fake plugins (section 4) and files in
  the fake's own extension (`.fk`), so neither mechanism above applies. The
  row becomes `none` (an `it` row) or goes (a `lib` row).
- **P - language output, into the plugin's crate.** The subject is what one
  language's plugin emits, or what the linker makes of it for that language.
  Linking acceptance tests become cases of that plugin's conformance kit
  (`plugins/<p>/conformance/`, run by `plugins/<p>/tests/conformance.rs`
  through the real `g-mesh plugins check`, whose `expect.toml` already speaks
  `[[callers]]`, `[[references]]`, `[[definition]]`, `[[implementations]]`,
  `[[imports]]`, `[[importers]]`); pure extraction tests go next to the
  crate's existing extraction tests. The core module goes. Go has no Rust
  crate: its language-output tests stay in core, narrowed to `go` (that costs
  nothing, since `plugins/go/` diffs already select only `core-spawns-go`).
- **E - the end-to-end layer, stays.** The subject is a real plugin process
  (its handshake through the shim, its lifetime, its real language server,
  a bundled manifest's paths). Narrowed to the plugins it needs through a
  single-plugin root (`common::real_plugin_root`, section 4).
- **S - static marker only.** The module starts no plugin (it reads files,
  manifests or models); the row lists a plugin only because of rule (b).
  Becomes `none` once the guard change in section 5(a) A4 lands; no test
  file changes. Section 3.1 holds the observation that confirms which rows
  start nothing.

Counts: **F 37, P 26, E 13, S 19** (95 spawn rows), plus the 20 rows already
`none`, which do not change (`it:nextest_wait_budgets` is listed below only
because it sits among the `it` rows; the 13 `lib:` none rows are not listed).

### 2.1 Every spawn row

| Row | Now | Class | After | Reason |
|---|---|---|---|---|
| `it:absent_language_field` | rust python | F | none | GM-503 absent-language answer is core's; the present language can be a fake, the absent one needs no plugin |
| `it:ambiguous_reexport_linking` | all 5 | P | removed | TS barrel ambiguity is the TS plugin's export facts plus tsserver; becomes a typescript conformance case ([[callers]], [[definition]]) |
| `it:cli_clean` | typescript | S | none | spawned nothing in the observation; `.ts` literal only (no walk) |
| `it:cli_clean_sweeping` | typescript | S | none | spawned nothing in the observation; `.ts` literal only |
| `it:cli_deps` | all 5 | E | typescript rust python go | `g-mesh deps --json` is a per-language user contract (docs/cli/deps-json.md); narrowed to the four languages it names (gdscript drops) |
| `it:cli_init` | all 5 | F | none | `g-mesh init` text and exit codes; any walking plugin serves |
| `it:cli_log_role` | all 5 | F | none | log prefix of the shared walk code; plugin-agnostic |
| `it:cli_model_fetch` | rust | S | none | model fetch spawns no plugin; `.rs` literal is a static marker |
| `it:cli_model_rerank_variant` | rust | S | none | same |
| `it:cli_reindex` | all 5 | F | none | index-vs-disk disagreement repaired by reindex; toy files carry the same shape |
| `it:cli_servers` | typescript | S | none | spawned nothing in the observation: reads manifests and probes servers; `.js` literals only |
| `it:cli_status` | all 5 | F | none | status text over a daemon's state; syntax-error file needs only a toy file the fake refuses |
| `it:cli_stop` | all 5 | F | none | stop of a detached daemon |
| `it:config_reindex_go` | go | E | go | go.mod delta through the Go plugin; Go has no Rust crate, so its output tests stay in core narrowed to go |
| `it:config_reindex_python` | python | P | removed | pyproject delta is the Python plugin's resolution facts; core's selective re-extract is already pinned on the fake by daemon::config_reindex::tests |
| `it:config_reindex_rust` | rust | P | removed | Cargo.toml delta is the Rust plugin's (plugins/rust/tests/workspace_changed.rs is the home) |
| `it:config_reindex_typescript` | typescript | P | removed | tsconfig delta is the TS plugin's (plugins/typescript/tests/resolution_delta.rs is the home) |
| `it:created_file_links_waiting_import` | typescript | F | none | core re-extracting only the importer on filesCreated (ADR 0026); toy `import FILE` resolves on presence. TS specifier cases (./m.js, index.ts) go to typescript imports tests |
| `it:cross_crate_reexport_callers` | rust | P | removed | CALLS through a crate re-export: Rust plugin facts + linker; becomes a rust conformance case ([[callers]]) |
| `it:daemon_build_staleness` | all 5 | F | none | daemon build generation check; plugin-agnostic |
| `it:daemon_core` | all 5 | F | none | daemon start, cold walk, restart without walk, JSON-RPC errors |
| `it:daemon_lifeline` | all 5 | F | none | lifeline pid shutdown of the daemon (plugins exit on stdin EOF either way) |
| `it:daemon_log_lines` | typescript | S | none | already on the stub (fake root); spawned nothing real; `.ts` literal only |
| `it:daemon_plugin_bin_dir` | rust | E | rust | the bundled rust manifest resolving ${G_MESH_BIN_DIR} in a release layout is the subject; it spawns a release-layout copy, which the observer does not wrap |
| `it:daemon_sigterm` | all 5 | F | none | SIGTERM stop of the daemon |
| `it:daemon_start_clears_dead_state` | typescript | S | none | spawned nothing in the observation (the daemon is stopped before any walk); `.ts` literal only |
| `it:default_export_linking` | all 5 | P | removed | TS default-export facts + tsserver; typescript conformance case ([[references]], [[definition]]) |
| `it:dynamic_import_resolution` | all 5 | P | removed | computed import() specifiers are TS extraction; typescript imports tests / conformance [[imports]] |
| `it:edit_timing_lines` | typescript | S | none | already on the stub (fake root); spawned nothing real; `.ts` literal only |
| `it:embed_model_selection` | rust | S | none | model selection CLI; spawns no plugin |
| `it:embedding_generation_pipeline` | typescript | F | none | walk -> backfill -> vectors; toy nodes with signatures give text to embed |
| `it:files_created_python` | python | P | removed | Python module presence moving resolution is the Python plugin's project model (plugins/python tests) |
| `it:files_created_typescript` | typescript | F | none | importer-first batch still resolving is core's filesCreated ordering (ADR 0026); toy import covers it |
| `it:first_query_after_walk` | all 5 | F | none | first outline after a fresh walk (GM-401): daemon timing, not parsing |
| `it:generic_reference_resolution` | all 5 | P | removed | generic type references are TS extraction; typescript conformance [[references]] |
| `it:gitignore_reevaluation` | typescript | F | none | .gitignore re-evaluation is core's walk/watcher |
| `it:go_plugin_fingerprint` | rust go | E | go | go build VCS stamping vs core fingerprint; builds its own go binary (not observed); rust is a static marker, so the row keeps go only |
| `it:handshake_independent_of_indexing` | all 5 | F | none | initialize/tools/list during a long walk; bulk-walk gate + a large scripted stream |
| `it:idle_lifecycle` | all 5 | F | none | two-tier idle timers, plugin sleep and respawn |
| `it:import_resolution` | all 5 | P | removed | TS import resolution; typescript conformance [[imports]]/[[importers]] |
| `it:incremental_embed_outside_lock` | all 5 | F | none | embedding outside the SQLite mutex on incremental reparse |
| `it:incremental_matches_full_reindex` | typescript rust go | P | go | a plugin's incremental diff equals its bulk rows: the ts and rust cases move to those crates; the go cases stay here (Go has no Rust crate), so the row keeps go only |
| `it:index_wait_progress` | all 5 | F | none | tool-call wait for the index |
| `it:last_used` | all 5 | F | none | meta.lastUsed bookkeeping |
| `it:layout` | rust | S | none | reads core/tests; `main.rs` literal is a static marker |
| `it:lazy_activation` | all 5 | F | none | nothing walks before a tool call needs it |
| `it:log_line_atomic` | rust | S | none | log_line! atomicity; no plugin |
| `it:mcp_e2e` | all 5 | E | all 5 | the one smoke test that the shipped plugin set boots through the real shim |
| `it:module_boundaries` | rust | S | none | source scan; static marker |
| `it:module_tree_refresh_rust` | rust | E | rust | a new Rust module file gets its container mid-session: needs edits after the walk, which the conformance kit cannot express |
| `it:multi_project_front` | all 5 | F | none | front + select_project switching daemons |
| `it:named_glob_shadowing` | rust | E | rust | the checked-in rust manifest's [plugin.reexports] rules reaching the composition root |
| `it:namespace_import_after_init` | all 5 | P | removed | TS namespace imports via init; typescript conformance [[callers]] |
| `it:namespace_import_resolution` | all 5 | P | removed | same over a cold start; typescript conformance [[callers]] |
| `it:nextest_wait_budgets` | none | - | none | already none |
| `it:offline_changes_reconcile` | typescript rust | F | none | reconcile_since_index after offline edits |
| `it:one_plugin_binary_missing` | rust python go | F | none | ADR 0021: a missing binary costs only its language; a fake present + a fake with a missing binary |
| `it:orphaned_daemon` | all 5 | F | none | daemon self-stop when root/exe deleted |
| `it:overload_call_binding` | all 5 | P | removed | toDeclaration on a call edge is TS semantic output (plugins/typescript/tests/overload_binding.rs) |
| `it:overload_call_resolution` | all 5 | P | removed | overloads through MCP; typescript conformance [[callers]]/[[definition]] |
| `it:overload_declaration_storage` | typescript | P | removed | declarations emitted by the TS plugin (plugins/typescript/tests/declarations.rs) |
| `it:plugin_bridge` | all 5 | E | typescript | the real daemon <-> real plugin wiring smoke test |
| `it:plugin_build_staleness` | typescript | F | none | already on the fake; typescript from literals |
| `it:plugin_check` | all 5 | F | go | toy cases already fake; the bundled-TS cases go to plugins/typescript/tests/conformance.rs (already there); the bundled-Go case stays (Go has no Rust crate) |
| `it:plugin_crash_recovery` | typescript | F | none | supervision after an out-of-band kill; the fixture's spawns.log gives the pid |
| `it:plugin_install` | rust | S | none | install/remove of an archive; static marker |
| `it:plugin_memory_limit` | all 5 | E | rust | GM-291's purpose is a real rust-analyzer against memoryLimitMb |
| `it:plugin_spawn_map` | rust | S | none | map guard; static marker |
| `it:plugins_die_with_daemon` | all 5 | E | typescript rust python go | every real plugin's lifetime ends with a killed daemon (GM-397); per-plugin compliance |
| `it:protocol_conformance` | typescript | S | none | NDJSON fixtures + in-memory index; no spawn |
| `it:python_later_binding` | python | P | removed | Python later binding; python conformance [[callers]]/[[references]] |
| `it:python_without_pyright` | python | E | python | the Python plugin's missing-pyright report through provenance |
| `it:reexport_linking` | all 5 | P | removed | TS barrels; typescript conformance [[callers]] |
| `it:reexport_member_linking` | rust python | P | removed | members through re-exports, rust and python conformance cases |
| `it:repeated_edits_through_a_warm_plugin` | all 5 | F | none | GM-293 was core's FK + replay; a scripted delete+upsert diff reproduces it |
| `it:replay_progress` | all 5 | F | none | prepare replay progress |
| `it:rust_block_use_imports` | rust | P | removed | Rust block-scoped use; rust conformance [[importers]] |
| `it:rust_enum_variants` | rust | P | removed | Rust variants; rust conformance [[definition]]/[[callers]]/[[references]] |
| `it:rust_glob_trait_overrides` | rust | P | removed | Rust glob trait overrides; rust conformance [[callers]]/[[implementations]] |
| `it:rust_python_qualified_paths` | rust python | P | removed | qualifiedPath emitted by the rust/python plugins (crate extraction tests) |
| `it:semantic_pass_trigger` | typescript | S | none | already on the stub (fake root); spawned nothing real; `"seed.ts"` literal only |
| `it:serving_while_indexing` | all 5 | F | none | shim retry during a long walk |
| `it:shim_handle_inheritance` | typescript | S | none | spawned nothing in the observation; `.ts` literal only |
| `it:stale_index_invalidation` | all 5 | F | none | old-generation index thrown away |
| `it:structural_does_not_wait_for_embeddings` | all 5 | F | none | structural tools vs search_code waits |
| `it:superseded_collapsed_call` | all 5 | F | none | store behaviour for a collapsed + semantic CALLS pair; scripted fileChanged diffs |
| `it:typescript_grammar_routing` | typescript | P | removed | .d.ts/.TS/.TSX grammar choice is the TS plugin's (plugins/typescript tests) |
| `it:typescript_workspace_reindex` | typescript | P | removed | the TS manifest's watch_files list (plugin crate pin); core routing of watch_files is already pinned on the fake by plugin_host::router::tests |
| `it:walk_follows_symlinks` | all 5 | E | typescript | ADR 0025: SDK walk through a symlink, one real SDK plugin is enough |
| `it:wedged_daemon` | typescript | S | none | the wedged daemon serves nothing, so nothing walks; spawned nothing; `.ts` literal only |
| `it:worktree_daemon_lifecycle` | all 5 | F | none | worktree removal and its daemon |
| `it:worktree_seed` | typescript | F | none | seed from main checkout + reconcile |
| `lib:daemon::member_name_collision_tests` | all 5 | P | removed | same-named members in find_callers/find_references, per language: the member naming is plugin output; each case becomes [[callers]]/[[references]] entries in that plugin's conformance cases (go's in plugins/go/conformance, run by core's plugin_check) |
| `lib:daemon::plugin_host::process::tests` | typescript | F | removed | spawn/relaunch/handshake mismatch on the fixture; the bundled-version handshake test moves to the TS crate |
| `lib:daemon::plugin_host::registry::tests` | all 5 | S | none | spawned nothing in the observation (its spawning tests already use test_plugin); the bundled-root test only fingerprints ../plugins, which rule (c) records as `none` |
| `lib:daemon::unlinked_usages_tests` | rust | E | rust | rust walk + scripted fake-lsp: the rust plugin's unresolved-usage output |

### 2.1.1 Observed after (D, GM-797/S28)

Every `it` row reset to `none`, then `scripts/test-plugin-spawns.sh observe
--write` at the D tip (cargo 1.100.1, `--profile default`, `real 688.01`,
`user 918.71`, `sys 446.69`, load average 8.1 at the end): 167 spawns, all by
core tests (1047 before). Result: **17 spawn rows, 92 rows** against the
predicted 15 and 89 (targets 16 and 90). Every difference from the After
column:

| Row | After | Observed | Why |
|---|---|---|---|
| `it:created_file_links_typescript` | (not a row) | typescript | its 7 TS-specifier tests were left in core on purpose (C1); the module stays, so its row does |
| `it:cross_crate_reexport_callers` | removed | rust | left in core on purpose (C2): its tests edit after the walk and compare with a full walk, which a conformance case cannot express |
| `it:incremental_matches_full_reindex` | go | rust go | its 4 rust cases were left in core on purpose (C2) beside the go case |
| `it:plugin_check` | go | rust python go | not foreseen by section 2.1: `the_rust_plugin_answers_unchanged_to_a_cargo_toml_version_bump` and `the_python_plugin_answers_unchanged_to_a_pyproject_version_bump` run the bundled rust and python plugins and stay in core |
| `it:go_plugin_fingerprint` | go | rust go | hand-kept, not observed (it builds its own go binary); the guard reads `include!("../../go_plugin_build_flags.rs")` as a rust marker, so the row must list rust |
| `it:daemon_plugin_bin_dir` | rust | rust | hand-kept, not observed (a release-layout copy the observer does not wrap); restored after `--write` set it to `none` |
| `lib:daemon::plugin_host::process::tests` | removed | none | the module still calls `PluginProcess::spawn` on the fixture, so guard rule (c) needs its row |

The three extra rows are `created_file_links_typescript`,
`cross_crate_reexport_callers` and `process::tests`; the two extra spawn
rows are the first two. The narrowed end-to-end rows (`cli_deps`,
`plugin_bridge`, `walk_follows_symlinks`, `plugin_memory_limit`,
`plugins_die_with_daemon`, `python_without_pyright`) equal the After column.

## 3. Target and selection

**Target: at most 16 spawn rows (predicted 15, from 95) and at most 90 rows
(predicted 89, from 115).** The 26 rows that go are the 25 P modules that
leave core and the `lib:` row of `plugin_host::process::tests`;
`plugin_host::registry::tests` stays as a `none` row (rule (c): it reads
`../plugins`).

Per plugin, for a diff under `plugins/<p>/` other than its `plugin.toml` or
`Cargo.toml`, with `--narrow` (what `scripts/test-local.sh` runs). The
selector words `test-select.sh` prints do not change (`plugin-<p>
core-spawns-<p>`); what changes is how much `core-spawns-<p>` holds:

| Plugin | Modules in `core-spawns-<p>` now | After | Tests that start `<p>` now (observed) | After | Sections reached now | After | Modules left |
|---|---|---|---|---|---|---|---|
| typescript | 68 | 5 | 186 | 13 | core-it, core-daemon | core-it | cli_deps, mcp_e2e, plugin_bridge, plugins_die_with_daemon, walk_follows_symlinks |
| rust | 68 | 8 | 153 | 31 | core-it, core-daemon | core-it, core-daemon | cli_deps, daemon_plugin_bin_dir, mcp_e2e, module_tree_refresh_rust, named_glob_shadowing, plugin_memory_limit, plugins_die_with_daemon, `daemon::unlinked_usages_tests` |
| python | 52 | 4 | 114 | 12 | core-it, core-daemon | core-it | cli_deps, mcp_e2e, plugins_die_with_daemon, python_without_pyright |
| gdscript | 44 | 1 | 99 | 1 | core-it, core-daemon | core-it | mcp_e2e |
| go | 48 | 7 | 107 | 19 | core-it, core-daemon | core-it | cli_deps, config_reindex_go, go_plugin_fingerprint, incremental_matches_full_reindex (go cases), mcp_e2e, plugin_check (bundled-Go case), plugins_die_with_daemon |

The plugin's own section (`plugin-<p>`) grows by the moved cases, and a TS
conformance case costs a `g-mesh plugins check` run (a walk plus vtsls) each.

Without `--narrow` (CI), a plugin-only diff selects `plugin-<p>` and every
core section, before and after: the plugin rows of `classify` (`test-select.sh:214-233`) keep
every core section for any plugin change. Nothing in this task changes that;
question 2 in section 8 asks whether it should.

The verify slice proves the change with:

```
printf 'plugins/typescript/src/lib.rs\n' > /tmp/p.txt
scripts/test-select.sh --narrow --paths-from /tmp/p.txt         # words, before and after
scripts/test-sections.sh filter core-spawns-typescript           # the filterset, before and after
cargo nextest list --workspace -E "$(scripts/test-sections.sh filter core-spawns-typescript)" | wc -l
```

once per plugin, on the release tip and on the task tip.

### 3.1 Observation

`scripts/test-plugin-spawns.sh check` ran once on this branch at `672f491c`
(cargo 1.100.1, `--profile default`, target cloned from the main checkout's,
the Go plugin binary copied from it): `real 711.97`, `user 1166.24`,
`sys 363.40`, load average 3.7 at the end. 1047 spawns were logged, all by
core tests; the map covers every one ("covers every observed spawn").

- 73 of the 95 spawn rows started a plugin in that run, from 261 tests.
- 22 rows started nothing. 19 are the S rows of section 2.1. The other three
  are kept in their class on purpose: `embedding_generation_pipeline` (its
  walking tests are `#[ignore]`d without model weights; they spawn when run
  with `--run-ignored`), `daemon_plugin_bin_dir` (it spawns a release-layout
  copy of the rust plugin, which the observer does not wrap) and
  `go_plugin_fingerprint` (it builds its own Go binary).
- Single-plugin over-listing the run also showed, and which section 2.1
  drops: `one_plugin_binary_missing` never started go, `plugin_check` never
  started gdscript, `walk_follows_symlinks` never started gdscript.
- The log and the full output stay in the scratchpad of this slice; the
  per-plugin test counts in the table above come from it.

## 4. Fake-plugin extensions

Today's fixture persona answers every request with `{}`, and its bulk walk
emits two fixed nodes. That serves tests about *which process is asked*, not
tests that query what was indexed after an edit. Four extensions close the
gap; the first carries almost every F test.

### X1. Toy extraction in the fixture persona

A fixture option `"extractor": "toy"` in `fake-plugin.json` (with
`"extension"`, default `".fk"`) makes the fixture answer from the toy
language in `plugins/sdk/fake/toy.rs` (`fn NAME`, `call NAME`, `use FILE
NAME`, `import FILE`) instead of `{}`, for the language `--language` names.
Every fixture log, gate and scripted answer keeps working; a scripted file
(X2, `semantic-pass.json`, `.<L>-bulk.ndjson`) wins over the toy answer.

Wire messages it must script:

| Message | Answer |
|---|---|
| handshake (sent first) | `language` = `--language`, as today |
| `--bulk-index <root>` | NDJSON of toy rows for every file under root ending in the extension: `File` node, `Function` nodes, same-file `CALLS`, `pending_symbol` placeholders for `use`, `IMPORTS` onto `resolved_module`/`external_module`; each node carries `language` = `--language` and `signature` = its declaration line (text for the embedding tests) |
| `fileChanged {filePath}` | toy `FileChangeDiff` for that file as it is on disk now, against the process's cache (first answer complete, later ones deletes + upserts); a deleted file answers its rows' deletes |
| `semanticPass {filePaths}` | toy semantic diff: `use` placeholders upgraded to resolved cross-file edges |
| `filesCreated` (notification, or request with id) | adds the paths to the file set; a request is acknowledged `{"acknowledged": true}` |
| `resolutionChanged`, `workspaceChanged` | as today (scripted file, else `unknown` delta / `{}`) |

The toy persona (`--toy <defect>`) keeps its language `fake` and `.fk`, so
`plugin_check.rs` sees no change. The `signature` field is added in fixture
mode only, for the same reason.

### X2. Scripted `fileChanged` answers

`file-changed.json` in the plugin directory: an object from `filePath` to an
array of `FileChangeDiff` results. The k-th `fileChanged` for a path (counted
from the `fileChanged <path>` lines already in `requests.log`, so the count
survives a relaunch) gets entry k; past the end, the last entry repeats. Read
per request. Needed where the diff's exact shape is the subject:
`superseded_collapsed_call` (a collapsed structural `CALLS` edge beside a
semantic one) and `repeated_edits_through_a_warm_plugin` (a symbol re-sent
as delete + upsert of the same id while unchanged edges into it are not
re-sent).

### X3. Helpers in `g_mesh::test_plugin`

- `install_toy(root, language, extension) -> PathBuf` and
  `install_toy_semantic_pass_capable(...)`: `install_inner` plus the X1
  options;
- `set_file_changed_answers(plugin_dir, file_path, &[&str])` for X2.

### X4. Plugin roots for integration tests (`core/tests/it/common/mod.rs`)

- `FakePlugins`: a temp discovery root; `toy(language, extension)` installs
  one (X3); `env()` gives `(PLUGIN_ROOTS_OVERRIDE_ENV, root)` for a daemon,
  shim or CLI `Command`. `plugin_build_staleness.rs:107-118` (B5) switches
  to it; the hand-written stub manifests of `semantic_pass_trigger.rs:60-70`,
  `daemon_log_lines.rs` and `edit_timing_lines.rs` (S rows) may follow, but
  nothing here requires it.
- `real_plugin_root(&["typescript"])`: a temp root holding copies of the
  named bundled plugins' directories' `plugin.toml` (the shape
  `add_real_rust_plugin`, `common/mod.rs:481`, already uses), for the E
  tests that need one real plugin and none of the others.

The slow-walk tests need nothing new: `gate_bulk_walks`/`open_bulk_walk_gate`
hold a walk, and `set_bulk_stream` makes one long enough to hold the SQLite
mutex for a batch commit. Crash tests read the pid from `spawns(dir)`.

## 5. Edit map

Line ranges are at `672f491c`. A "whole file" move gives the file's length.

### (a) Fake-plugin extensions: one slice, first

| Id | Site | Change |
|---|---|---|
| A1 | `plugins/sdk/fake/toy.rs:77` (`LANGUAGE`), `:110-131` (`node`), `:162-270` (`extract`), `:272-294` (`walk`, `walk_all`, `.fk` at `:279`), `:395-430` (`bulk`), `:436-501` (`file_changed`), `:509-526` (`semantic_pass`) | a `Dialect { language, extension, signatures }` passed through these instead of the constants; `run` (`:316-393`) builds the toy one (`fake`, `.fk`, no signatures) |
| A2 | `plugins/sdk/fake/main.rs:1-77` (module doc), `:92-111` (consts: `FILE_CHANGED_ANSWER`), `:117-125` (`Options`: `extractor`, `extension`), `:246-288` (`fixture`), `:290-345` (`fixture_frame`: `filesCreated` to the toy file set), `:347-388` (`fixture_answer`: X2 first, then toy, then `{}`), `:390-438` (`fixture_bulk`: toy walk when no `.<L>-bulk.ndjson`) | X1, X2 |
| A3 | `core-index/src/test_plugin.rs:1-140` (module doc), `:381-401` (`install_inner`), `:695-702` (`Options`), `:706-725` (`write_options`), after `:591` (`set_bulk_stream`) | X3 |
| A4 | `core/tests/it/plugin_spawn_map.rs:1-33` (doc), `:178-193` (`text_markers`), `:331-345` (rule (b) loop in `violations`) | rule (b), two arms. (1) In a module whose source mentions `PLUGIN_ROOTS_OVERRIDE` or `FakePlugins` and does not name `plugins/<p>`, `g-mesh-plugin-<p>` or `real_plugin_root(&["<p>"...])`, extension literals are not markers (its plugin set is whatever its root holds); `real_plugin_root` arguments become markers. (2) A `MARKERS_NOT_SPAWNS` list names the S modules (section 2.1) whose literals are file names, not spawns, each with its reason; their rows may be `none`. Full CI's `scripts/test-plugin-spawns.sh check` fails if one of them ever starts a plugin, because its row then lacks it. Its own tests (`:514-690`) gain one case per arm |
| A5 | `core/tests/it/common/mod.rs:434-512` | X4 |
| A6 | `plugins/sdk/tests/fake_plugin.rs` | one test per X1 wire row and per X2 rule, over the real binary |

### (b) Test moves, each group one slice

Order: A first; B1-B5 and C1-C2 in parallel after it (disjoint files; each
edits only its own map rows); D last. Each group sets its rows by hand to
what section 2.1 says (the guard passes on a row that lists more than its
markers, and `check` only warns on a stale entry, so an unfinished neighbour
does not fail). Moved tests keep every assertion; only file names change
(`src/a.ts` becomes `src/a.fk`) and fixtures become toy text where a fixture
is needed.

| Group | Files (lines) | Kind | Footprint |
|---|---|---|---|
| **B1** daemon lifecycle | `daemon_core.rs` (531), `daemon_lifeline.rs` (337), `daemon_sigterm.rs` (195), `daemon_build_staleness.rs` (375), `orphaned_daemon.rs` (666), `cli_stop.rs` (418), `stale_index_invalidation.rs` (292), `idle_lifecycle.rs` (533), `last_used.rs` (227) | F | 9 files, ~3.6k lines; root swap + `.fk` renames |
| **B2** CLI and the S rows | `cli_init.rs` (268), `cli_log_role.rs` (41), `cli_reindex.rs` (559), `cli_status.rs` (594); the 19 S rows of section 2.1 set to `none` (map only; their modules are listed in A4's `MARKERS_NOT_SPAWNS`, so no test file changes) | F, S | 4 files, ~1.5k lines + 19 rows |
| **B3** lazy indexing and the MCP surface | `lazy_activation.rs` (571), `index_wait_progress.rs` (491), `first_query_after_walk.rs` (378), `handshake_independent_of_indexing.rs` (408), `serving_while_indexing.rs` (376), `structural_does_not_wait_for_embeddings.rs` (253), `replay_progress.rs` (501), `multi_project_front.rs` (784) | F | 8 files, ~3.8k lines; gates and long scripted streams |
| **B4** edits, reconcile, watcher | `offline_changes_reconcile.rs` (434), `worktree_seed.rs` (576), `worktree_daemon_lifecycle.rs` (576), `gitignore_reevaluation.rs` (509), `created_file_links_waiting_import.rs` (964), `files_created_typescript.rs` (43), `repeated_edits_through_a_warm_plugin.rs` (413), `superseded_collapsed_call.rs` (387), `incremental_embed_outside_lock.rs` (360), `embedding_generation_pipeline.rs` (427) | F (+ the TS-specifier cases of `created_file_links_waiting_import` to C1) | 10 files, ~4.7k lines; the heaviest, may split B4a (first five) / B4b |
| **B5** supervision | `plugin_crash_recovery.rs` (107), `one_plugin_binary_missing.rs` (744), `absent_language_field.rs` (365), `plugin_build_staleness.rs` (397), `plugin_check.rs` bundled-TS cases (`:119-130` helpers and the tests that call them), `core/src/daemon/plugin_host/process/tests.rs:399-652` (`typescript_manifest` users; `:590-652` bundled-version test to the TS crate) | F | 4 files + 2 partial |
| **C1** TypeScript | to `plugins/typescript/conformance/cases/<case>/{project,expect.toml}`: `ambiguous_reexport_linking.rs` (205), `default_export_linking.rs` (277), `generic_reference_resolution.rs` (212), `import_resolution.rs` (262), `namespace_import_after_init.rs` (199), `namespace_import_resolution.rs` (214), `overload_call_resolution.rs` (279), `reexport_linking.rs` (209); to crate tests: `dynamic_import_resolution.rs` (186) → `tests/imports.rs`, `typescript_grammar_routing.rs` (73), `overload_declaration_storage.rs` (207) → `tests/declarations.rs`, `overload_call_binding.rs` (237) → `tests/overload_binding.rs`, `config_reindex_typescript.rs` (386) → `tests/resolution_delta.rs`, `typescript_workspace_reindex.rs` (149) → manifest pin, ts cases of `incremental_matches_full_reindex.rs`; the TS member cases of `core/src/daemon/member_name_collision_tests.rs`; `plugins/typescript/tests/conformance.rs:31-140` gains a loop over `cases/` | P | 14 core files out, 1 conformance runner, ~10 cases |
| **C2** Rust, Python, GDScript, Go | rust conformance cases: `cross_crate_reexport_callers.rs` (266), `rust_block_use_imports.rs` (226), `rust_enum_variants.rs` (200), `rust_glob_trait_overrides.rs` (223), rust half of `reexport_member_linking.rs` (139); python cases: `python_later_binding.rs` (150), python half of `reexport_member_linking.rs`; crate tests: `rust_python_qualified_paths.rs` (133), `config_reindex_rust.rs` (137) → `plugins/rust/tests/workspace_changed.rs`, `config_reindex_python.rs` (139), `files_created_python.rs` (119), rust cases of `incremental_matches_full_reindex.rs`; the rust/python/gdscript/go cases of `member_name_collision_tests.rs` (590) (go to `plugins/go/conformance/expect.toml`); `plugins/{rust,python,gdscript}/tests/conformance.rs` gain the `cases/` loop | P | 11 core files out, 3 conformance runners |
| **D** end-to-end narrowing, map, docs | `real_plugin_root` in `cli_deps.rs` (530), `plugin_bridge.rs` (275), `walk_follows_symlinks.rs` (162), `python_without_pyright.rs` (194), `plugins_die_with_daemon.rs` (262), `plugin_memory_limit.rs` (743); `go` cases of `incremental_matches_full_reindex.rs` left in place; the map rewritten from an observation (every `it` row set to `none`, the `lib` rows of moved modules deleted, then `scripts/test-plugin-spawns.sh observe --write`, which only adds); `core/tests/it/main.rs` `mod` lines of removed modules; ADR 0031 paragraph on `core-spawns-<p>` | E + map | 6 files narrowed, map, ADR |

`observe --write` never drops a listed plugin, so D resets the rows before it
writes; the result must equal section 2.1's "After" column, and any
difference is a finding, not an edit.

## 6. Review and verify

Review (each group): every assertion of a moved test exists after the move,
in the new place (count `assert` per test before and after, and read any
whose count changed); no F module names a real plugin path, binary or
extension; no P case lost an expectation that its MCP call made (an
assertion the kit cannot express stays in core in the same module, narrowed).

Verify (once, at D): `scripts/test-local.sh --base release-4.45.0`, the five
before/after selections of section 3, `scripts/test-plugin-spawns.sh check`
(no missing spawn; the warnings list must be empty for the rows section 2.1
keeps), and the controls below. Each control is a core revert that a test now
on the fake must catch; it must fail with the named test.

| # | Revert (in production code) | Must fail |
|---|---|---|
| 1 | `bulk_index::run_with_progress`: skip `purge_language` after a failed language | `daemon::bulk_index::tests::a_plugin_that_fails_mid_stream_has_its_committed_rows_purged` (lib); `one_plugin_binary_missing` does not catch it: a missing binary writes no rows, so there is nothing to purge |
| 2 | `reconcile_since_index` (`core/src/daemon/plugin_host/reconcile.rs:487`): return without reconciling | `offline_changes_reconcile` |
| 3 | `plugin_host::supervisor`: do not relaunch after an unexpected exit | `plugin_crash_recovery` |
| 4 | `ingest::apply`: drop the `filesCreated` notification before routing a batch | `files_created_typescript` (toy import) |
| 5 | the GM-293 fix: enforce foreign keys on the daemon connection again | `repeated_edits_through_a_warm_plugin` (X2 diffs) |
| 6 | `daemon::lifecycle`: ignore the idle timeout | `idle_lifecycle` |
| 7 | `GMeshMcpServer::instructions` (`core-mcp/src/lib.rs:654`): take the store lock again (the GM-394 defect) | `handshake_independent_of_indexing` |
| 8 | `embedding` incremental path: compute embeddings under the store lock (GM-396) | `incremental_embed_outside_lock` |

The verify slice pins each revert to its exact lines before building; the names above locate the site. Plus one control per persona extension, in the SDK: X1 with `fileChanged`
answering `{}` must fail a B4 test; X2 with the count ignored must fail
`repeated_edits_through_a_warm_plugin`. Controls run in a throwaway worktree,
one build per binary (`--test it` for core, `--test fake_plugin` for the SDK).

Windows: the verify slice reads the CI run of the release tip for the moved
modules on `x86_64-pc-windows-msvc`.

## 7. Risks

- **Coverage leaves the real chain.** A real plugin's wire output no longer
  meets core's lifecycle code in 37 modules. What stays real: `mcp_e2e`
  (every shipped plugin through the shim), `plugin_bridge` (daemon to TS
  plugin and back), `plugins_die_with_daemon`, `plugin_memory_limit`,
  `cli_deps`, and each plugin's conformance kit, which already runs the real
  plugin through the real `g-mesh plugins check` (walk, incremental edits,
  semantic pass, linking). A defect that needs a real plugin's *timing*
  (a slow tsserver start racing a core timeout) is the class most likely to
  slip; the full CI run on every batch still runs the conformance kits.
- **A core change no longer runs the moved P tests in CI's core sections.**
  Their new home is `plugin-<p>`, which a core-only diff does not select;
  only the batch-end full CI runs them. This already holds for the existing
  conformance kits.
- **Toy drift.** If the toy language stops looking like a real plugin's
  output (e.g. a wire field real plugins send and the toy omits), F tests
  pass on shapes production never sees. Mitigation: the toy is the
  `plugins check` baseline (`--toy none` passes every check), so it stays
  conformant by construction; A6 pins the fixture mode to the same rows.
- **Static guard loosened.** A4 trusts a module that uses a fake root. A test
  that also reaches a real plugin by some path the guard cannot see is
  caught only by `scripts/test-plugin-spawns.sh check` in full CI.
- **Conformance cases cost time in plugin sections.** Each TS case is one
  more `plugins check` with vtsls; ~10 cases may add a few minutes to
  `plugin-typescript`. If that matters, cases can share one project.
- **Windows CI.** Today many of these modules run real plugins on Windows
  (tsserver, rust-analyzer, pyright via node), where startup time has been
  the source of slow and flaky runs. The fake is a Rust binary with
  `.exe` handled by `write_options` (`test_plugin.rs:708`), so moved tests
  should get faster and steadier there. Risks: X1's file-set walk must use
  `/` separators (toy's `walk` already joins components with `/`), and
  gate files polled every 5 ms behave the same on NTFS. Modules that are
  `cfg(unix)` today stay so; nothing here widens a Unix-only test.

## 8. Questions for the owner

1. **Language tests: move into the plugin's own checks, or only narrow
   them?** 26 core tests check what one language's plugin produces (for
   example "find_callers on a function re-exported through a TypeScript
   barrel lists its caller"). Option A (recommended): turn each into an entry
   of that plugin's own conformance check (the file of expected answers each
   plugin already has), so the test runs when that plugin changes and core
   no longer carries it; typescript then drops from 68 core modules to 5.
   Cost: one more slice and ~10 extra plugin-check runs (a few minutes) in
   the TypeScript plugin's test section. Option B: keep them in core but let
   each start only its own plugin; typescript would stay at ~20 modules and
   no test file moves.
2. **Should CI also narrow plugin-only changes?** Today a change only inside
   a plugin runs every core test section in CI (local runs already narrow).
   After this task the core tests that start a real plugin are about 15.
   Option A (recommended for now): leave CI as it is; the gain here is local
   runs, and CI keeps its safety margin. Option B: let CI run only that
   plugin's section plus the ~15 core tests that start it, which could cut a
   plugin-only CI run by most of its core time, at the risk that a core test
   the map misses would only fail at the batch-end full run.

## 8.1 Owner decisions (2026-12-28)

- Design: "Утверждаю (Recommended)".
- Question 1: "Перенести в проверки плагина (Recommended)" - language-output tests move into each plugin's conformance cases or crate tests (C1, C2).
- Question 2: "CI пока не трогать (Recommended)" - CI keeps running every core section on a plugin-only change; only local selection narrows.

## Appendix A: cross-file questions and what answered them

The g-mesh server indexes the main checkout, which matched this tip. Its
Rust semantic tier was `absent` for every call below, so `test_plugin::*`
usages came back as `unlinkedUsages` (calls through `use super::*` or the
`g_mesh::test_plugin` re-export), not as resolved rows. Each such answer was
completed with one grep for the single known symbol, as the rules allow.

| Question | Call | Answer |
|---|---|---|
| Who uses `test_plugin`? (module) | `get_dependencies` Incoming, `core-index/src/test_plugin.rs`, depth 1 | resolved to module `g_mesh_index::test_plugin`; one importer, `core/src/lib.rs` (the `pub use g_mesh_index::test_plugin` re-export under `testkit`) |
| Who calls `test_plugin::install`? | `find_references` `symbol_id` of `test_plugin::install` | 0 resolved; 22 unlinked in 9 files: `daemon/bulk_index.rs`, `plugin_host/registry/tests.rs`, `plugin_host/supervisor/tests.rs`, `daemon/failed_language_tests.rs`, `daemon/tests.rs`, `daemon/activation/tests.rs`, `plugin_host/router/tests.rs`, `daemon/semantic.rs`, `daemon/workspace_reindex.rs` |
| Who counts spawns? | `find_references` `test_plugin::spawns` | 0 resolved; 5 unlinked in `daemon/tests.rs`, `activation/tests.rs`, `config_reindex/tests.rs`, `registry/tests.rs` |
| Who scripts bulk streams? | `find_references` `test_plugin::set_bulk_stream` | 0 resolved; 18 unlinked in `workspace_reindex.rs`, `activation/tests.rs`, `bulk_index.rs`, `config_reindex/tests.rs` |
| Completion of the three above | `grep -rln test_plugin` over `core core-index core-mcp core-embed` | 16 files: the 9 above plus `cli/status/tests.rs`, `config_reindex/tests.rs`, `watcher/batch/tests.rs`, `core/tests/it/plugin_memory_limit.rs` (doc mention only), `core/tests/scripts/main.rs` and `module_cycles_script.rs` (a module name, not a use), `core-index/src/lib.rs` |
| Who calls the toy persona? | `find_callers` `toy::run` | resolved: `main` in `plugins/sdk/fake/main.rs` only (6 unlinked rows are other functions named `run`) |
| Who starts the fake binary (any persona)? | not a code edge (a manifest `command` string); grep `g-mesh-fake-plugin` | `core-index/src/test_plugin.rs` (fixture persona, `--dir`), `core/tests/it/semantic_pass_trigger.rs`, `daemon_log_lines.rs`, `edit_timing_lines.rs` (stub), `plugin_build_staleness.rs` (stub, language `fake`), `plugin_check.rs` (toy), `core/tests/scripts/release_packaging_scripts.rs` (not shipped check), `plugins/sdk/tests/fake_plugin.rs` |
| Why does a walking test start all five plugins? | `search_code` "spawn every discovered plugin at daemon start or activation" | `daemon::startup::start_services` (registry spawns lazily; the bulk walk takes its own copy of every discovered manifest), then `bulk_index::run_with_progress` (`core/src/daemon/bulk_index.rs:139`): one walk per discovered manifest |
| Which tests spawn which plugin? | runtime fact, not in the graph: `scripts/test-plugin-spawns.txt`, the guard's rules (`plugin_spawn_map.rs:1-33`), and the observation in section 3.1 | section 2.1 |
