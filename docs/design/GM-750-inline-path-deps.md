# GM-750: do inline `crate::` paths produce dependency edges?

Verdict: **not reproduced. Inline paths already produce dependency edges,
and tests already pin that.** Recommendation: close GM-750 with no code
change, and cancel slices S2-S4.

## The question

`get_dependencies` answers "which modules does this file depend on". In Rust
a file can depend on another module in two ways:

- a `use` line at the top: `use crate::embedding::rerank;`
- a full path written in the code, with no `use`:
  `crate::embedding::settings::embedding_settings(...)` (an "inline path").

GM-718 reported that the second kind was missing from the answer
(`config/mod.rs` -> `embedding` via `crate::embedding::DEFAULT_MODEL_NAME`).
That line was later removed by GM-745, so a live example was needed.

## What was reproduced

Installed g-mesh, index of the main checkout at `ac1cb590` (the GM-750 branch
has no code changes from it).

`core/src/mcp/search_code.rs` has these module-level `use` lines into
`crate::embedding`: `ce_text`, `rerank`, and `EmbeddingPipeline` (the
`embedding` module itself). It has no `use` of `crate::config`,
`crate::embedding::settings`, `crate::embedding::pipeline`,
`crate::embedding::text` or `crate::embedding::backfill`. Those are reached
only through inline paths, all inside the file's test module (lines 795,
1034-1126).

Call: `get_dependencies(direction: Outgoing, file_path:
"core/src/mcp/search_code.rs", max_depth: 1, max_fanout: 100)`.

Result: 32 modules, `truncated: false`. Among them, every inline-only module:

| Module in the result | Reached only by |
|---|---|
| `g_mesh::embedding::settings` | `crate::embedding::settings::embedding_settings(...)` (line 795) |
| `g_mesh::config` | `crate::config::EmbeddingConfig::default()` (line 795) |
| `g_mesh::embedding::pipeline` | `crate::embedding::pipeline::embed_node(...)` (line 1045) |
| `g_mesh::embedding::text` | `crate::embedding::text::EmbedInput { .. }` (line 1049) |
| `g_mesh::embedding::backfill` | `crate::embedding::backfill::purge_noise_vectors(...)` (line 1126) |

So an inline `crate::` path does create the edge, in a call, in a call
argument, in a struct literal, and inside a test module.

The original GM-718 shape was a path used as a method receiver inside a
struct literal: `Self { model: crate::embedding::DEFAULT_MODEL_NAME.to_string() }`.
Reading the code (below), that shape takes the same route as the cases above:
the struct literal's children are walked, `.to_string()` is a method call
whose receiver is walked, and the receiver is a `scoped_identifier`.

A separate fixture crate was not queried: the g-mesh server in this session is
rooted at the main checkout and offers no `select_project`, so it cannot index
a scratch crate. The existing tests below already are such fixtures.

## Why it works (where the edge comes from)

All in `plugins/rust/src/extractor/bodies.rs`:

- `visit` (lines 175-266) walks every function body. A `scoped_identifier`
  (`a::b::c`) or `scoped_type_identifier` goes to `path_use`; a
  `call_expression` goes to `call` (628-656), which sends a path callee to
  `path_use` and a method receiver to `receiver_call` (662-697), which visits
  the receiver.
- `path_use` (1331-1351) calls `path_import` for every path.
- `path_import` (1360-1380) takes the path minus its last segment (minus two
  when the second-to-last is a type, as in `T::new`), resolves it to a module
  of this project, and records an import edge to that module with
  `emitter.module_import`, unless the module is the file's own module or the
  path is a `pub(in ...)` visibility.

`get_dependencies` reads those import edges like the ones from `use` lines.

This was added by `ba3bb946` ("draw Rust import edges for block-scoped use and
inline module paths"), released in v4.31.0 (2026-11-16), eight days before
GM-718 (2026-11-24). Tests that already pin it:

- `plugins/rust/src/extractor/tests/block_imports.rs`:
  `an_inline_module_path_imports_the_module_it_goes_through`,
  `a_child_module_path_imports_the_child_and_an_own_module_path_nothing`,
  `a_path_in_macro_arguments_imports_its_module`,
  `a_qualified_self_path_imports_both_of_its_paths`,
  `a_restricted_visibility_path_draws_no_edge`,
  `attribute_paths_and_arguments_import_their_modules`.
- `core/tests/it/rust_block_use_imports.rs`:
  `incoming_lists_block_use_inline_path_and_parent_module_importers`
  (end to end through the MCP server; `src/inline.rs` calls
  `crate::cli::clean::run()` with no `use`).

## Why GM-718 may have seen a miss

Not determinable now; the example is gone. Likely candidates, none checkable
after the fact:

1. The result lists modules by name (`g_mesh::embedding`) with
   `filePath: null`. A reader scanning for a file path
   (`core/src/embedding/mod.rs`) can miss a row that is there.
2. A stale index or an installed binary older than v4.31.0 at the time.

## Known gap, not this bug

The tool's own hint says what is still not covered: a module reached only via
a glob `use`, inside a `macro_rules!` body or a fn-local `mod`, and **an
external crate named only inline** (for example `serde_json::to_string(x)`
with no `use serde_json`). `path_import` only records modules of this project.
External crates written in a `use` line do appear (`rmcp`, `anyhow`, `std`
above). If an edge to an external crate named only inline is wanted, that is
a new feature with its own trade-off (noise: every `std::mem::take(...)` would
add an edge to `std`), and should be a separate task, not GM-750.

## Recommendation

Close GM-750 as "not reproduced; already fixed in v4.31.0 by `ba3bb946` and
pinned by the tests listed above". Cancel S2-S4. Optional follow-up for the
owner to decide: a task for edges to external crates named only inline.
