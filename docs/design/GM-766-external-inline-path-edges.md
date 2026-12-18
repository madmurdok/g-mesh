# GM-766: dependency edges for external crates named only inline

Design slice S1. Follow-up of GM-750 (`docs/design/GM-750-inline-path-deps.md`,
section "Known gap, not this bug").

## The question

`get_dependencies` Outgoing for a Rust file lists the external crates the file
names in a `use` line, and the project modules it reaches by an inline path
(`crate::a::f()`, `g_mesh_base::x::f()`). It does not list an external crate
the file reaches only by an inline path, such as `serde_json::to_string(x)`
with no `use serde_json`. Should it?

## 1. How external crates appear today

A `use serde_json::json;` goes through `Bodies::use_leaf`
(`plugins/rust/src/extractor/decls.rs`, ~710-740): `resolve_module_path`
answers `PathTarget::ExternalCrate("serde_json")`, and `use_leaf` calls
`import_edge` -> `Emitter::module_import` (`plugins/rust/src/extractor/emit.rs`
211-223), which adds an `external_module` node named after the crate
(`Emitter::external_module`, SDK `plugins/sdk/src/emit.rs` 128-134; the node id
is per file, `node_id(path, Module, name, "external_module")`) and an
`IMPORTS` edge from the File node to it, `resolved: false`, with the path as
its `specifier`. The SDK's edge id is `(from, IMPORTS, to)` with no
specifier (`plugins/sdk/src/emit.rs` 159), so a file has at most one edge per
crate however often it names it.

Core stores the edge as any other (`core/src/ingest/convert.rs`
`to_edge_record`), and `get_dependencies` (`core/src/mcp/get_dependencies.rs`
`handle` -> `from_file` -> `from_root` -> `bound_walk`) walks `IMPORTS` edges
and returns each target as a row. No core change is needed for new edges of
this shape.

Real example (g-mesh tool, main checkout index):

- `get_dependencies(Outgoing, core/src/cli/debug_candidates.rs, depth 1)` - the
  file has `use serde_json::json;` (line 12) and also calls
  `serde_json::to_string_pretty` inline (line 66). Rows: `g_mesh`,
  `g_mesh::project_detect::*`, `anyhow`, **`serde_json`**, `std`, each
  `kind: Module`, `filePath: null`.
- `get_dependencies(Outgoing, core/src/mcp/get_file_outline.rs, depth 1)` - the
  file names `serde_json::Value` / `serde_json::from_str` five times (lines
  213-480, in its test module) and has no `use serde_json`. Its 18 rows include
  `rmcp`, `rusqlite`, `serde`, `std`, but **no `serde_json`**. This is the gap.
- Control for the workspace case: `core-index/src/plugin_manifest.rs` calls
  `g_mesh_manifest::parse` inline only (line 409) and its rows do include
  `g_mesh_manifest`: a workspace crate is a project container, so
  `path_import` already draws it.

Why the gap: `Bodies::path_import` (`plugins/rust/src/extractor/bodies.rs`
1360-1380) returns unless `resolve_module_path` answers
`PathTarget::Container` and the project holds that container. An
`ExternalCrate` answer is dropped.

g-mesh calls used:

| Question | Call | Answer |
|---|---|---|
| Callers of `path_import` | `find_callers(symbol_name: path_import)` | `Bodies::nested_path_imports` (1163), `Bodies::token_tree_imports` (1200), `Bodies::path_use` (1331); complete (`hasMore: false`) |
| Its source | `find_definition(extractor::bodies::Bodies::path_import)` | 1360-1380 |
| Who answers `get_dependencies` | `find_callees(mcp::query::dependencies)` -> `find_callees(mcp::get_dependencies::handle)` -> `find_callees(from_file)`, `find_callees(bound_walk)` | `handle` -> `from_file`/`from_module`/`continued` -> `from_root` -> `bound_walk` (`IMPORT_EDGE = "IMPORTS"`) |
| Where plugin edges become rows | `get_file_outline(core/src/ingest/convert.rs)` | `to_edge_record` 195-217, `to_node_record` 81-142 |

`path_use` is reached from `visit` for every scoped path in a body, from
`call` for path callees, and from `macro_invocation` (1137-1157) for a macro's
own path (`serde_json::json!`); `token_tree_imports` reads paths inside macro
arguments. So one change in `path_import` covers calls, types, macro names,
macro arguments, attributes, impl clauses and qualified selves at once.

## 2. Numbers on the g-mesh repo

Script: `/private/tmp/claude-501/s/893860484389/scratchpad/inline_ext.py`
(scratch, not committed). **Regex scan**, not tree-sitter. Per tracked `.rs`
file (527): strip comments (doc comments, so doctests too) and string/char
literals, take the crate names bound by `use`/`extern crate` items as "covered",
delete those items, then count path roots `name::` not preceded by `::`, an
identifier character or `$`. A root counts only if it is `std`/`core`/`alloc`/
`proc_macro` or a dependency key (`-` read as `_`) of the nearest `Cargo.toml`
- the same gate proposed in section 5. Workspace crates
(`g_mesh_*`) are reported apart: they already get edges.

Error modes: counts paths in `macro_rules!` bodies and `cfg`-disabled code;
misses `::name::` leading-colon paths; a local module or binding spelled like
a dependency counts as the crate; a `use` anywhere in the file (a fn body, a
test module) covers the whole file, which matches the file-level edge. The
"src" bucket includes inline `#[cfg(test)] mod tests` in source files. Three
fixture projects (`GM-519-fixtures`, conformance, release smoke) add 2 pairs
and are left out below.

| | file->crate pairs with inline paths | occurrences | pairs already covered by a `use` | **new pairs (rows that would appear)** | new occurrences | files |
|---|---|---|---|---|---|---|
| std/core/alloc | 316 | 2837 | 289 | **27** (all `std`) | 87 | 27 |
| third-party | 658 | 3059 | 232 | **426** | 2096 | 298 |
| (of which src files) | 299 | 1538 | 104 | 195 | 966 | 135 |
| (of which test files) | 359 | 1521 | 128 | 231 | 1130 | 163 |
| workspace crates (already edges) | - | - | - | 29 pairs, no change | - | - |

New third-party pairs by crate: `tempfile` 187, `serde_json` 78, `anyhow` 32,
`toml` 28, `tokio` 21, `rusqlite` 13, `dirs` 9, `rmcp` 9, `libc` 8,
`tree_sitter` 8, `serde` 6, `tree_sitter_python` 5, `tree_sitter_rust` 5, 13
crates with 1-2.

312 of 527 files would gain at least one row; the most any file gains is 5
(`core/src/cli/plugin_check/expectations/tests.rs`), typically 1.

Reading: `std` is already listed for almost every file (289 of 316 pairs via
`use std::...`), so adding inline `std` costs 27 rows. Third-party is where
the gap is: 426 of 658 file->crate dependencies (65%) are invisible today,
most of them `tempfile::tempdir()` and `serde_json::...` in tests.

## 3. std / core / alloc

Edge, the same as a third-party crate. Reasons:

- Consistency: `use std::path::PathBuf;` already yields a `std` row. Leaving
  out only the inline ones makes the `std` row's presence depend on spelling,
  which is exactly the kind of "is it there or not" doubt GM-718 ran into.
- Cost: 27 extra rows across 27 files, one each.
- No separate flag: the row already says what it is (`kind: Module`,
  `filePath: null`, `qualifiedName: std`); an agent that wants project-only
  dependencies already filters on `filePath`/the crate prefix. A new flag
  would be a wire/schema change for no gain.

`proc_macro` is treated like `std`. Primitive roots (`u32::MAX`,
`str::from_utf8`) are not crates and must draw nothing.

## 4. Options

Unit of edge first: **per occurrence is not on the table**. The SDK's edge id
is `(file, IMPORTS, node)`, so the graph keeps one edge per file->crate already
for `use` lines; per-occurrence would need a new edge identity and would
show up only as duplicate rows. All options below are one edge per
file->crate.

| Option | What an agent asking "what does this file depend on" gets | Noise | Value |
|---|---|---|---|
| A. No change, document | Unchanged; hint keeps "an external crate named only inline" | none | none; 426 third-party deps stay invisible, the hint keeps telling agents the answer is incomplete |
| B. Third-party only | `serde_json` appears for `get_file_outline.rs`; inline-only `std` still missing | +426 rows | closes most of the gap; leaves a spelling-dependent `std` row |
| C. All external crates (sysroot + Cargo deps) | B plus `std` wherever any `std::` path is written | +453 rows (+27 over B) | complete and consistent with `use`; hint loses the clause |
| D. Every `ExternalCrate` answer, ungated | C plus a fake crate row for any unknown lowercase root: a project module reached through a glob `use` (`use crate::a::*; schema::f()` -> crate `schema`), a primitive (`u32::MAX` -> crate `u32`) | false rows | wrong edges; ruled out |

## 5. Recommendation: option C

Draw the `IMPORTS` edge for an inline path whose root `resolve_module_path`
answers `ExternalCrate(name)`, **only when `name` is a sysroot crate
(`std`, `core`, `alloc`, `proc_macro`) or a Cargo dependency of this crate's
package** (`ProjectContext::is_dependency(&module.crate_root, name)`). That
gate is the exact complement of the one `glob_may_bind` already uses to decide
a root is never a project item, so a glob-reached project module or a
primitive can never become a crate row.

### Edit map

Change:

- `Bodies::path_import`, `plugins/rust/src/extractor/bodies.rs` 1360-1380:
  replace the `let PathTarget::Container(container) = ... else { return }`
  with a `match`: `Container` keeps today's checks; `ExternalCrate(name)` with
  the gate above calls
  `self.emitter.module_import(PathTarget::ExternalCrate(name), &spell(prefix), range)`;
  anything else returns. Keep the `visibility_modifier` early return and the
  type-qualifier trimming as they are (so `std::collections::HashMap::new()`
  goes through `std::collections`, `HashMap::new()` draws nothing). Update the
  doc comment ("Only a container ..." -> also a known external crate).
- `NEVER_A_PROJECT_ITEM`, `bodies.rs` 115-137: split out the four sysroot
  names into their own constant (e.g. `SYSROOT_CRATES`) that both
  `NEVER_A_PROJECT_ITEM`'s users and the new gate read, so the two lists
  cannot drift. A small helper `fn is_known_crate(&self, name, module) -> bool`
  next to `glob_may_bind` (1441-1447) keeps the gate in one place;
  `glob_may_bind` may use it too.
- `core/src/mcp/session_hints.rs` 154-155: drop "or an external crate named
  only inline" from the `truncated: false` hint.

Read (no change expected): `resolve_module_path` (`keys.rs` ~260-300; a
`Name` root that is not a project crate, a declared module or an import is
`ExternalCrate`), `Emitter::module_import` (`emit.rs` 211-223),
`Bodies::use_leaf` (`decls.rs` ~710-740, the `use` path for comparison),
`ProjectContext::is_dependency` (`plugins/rust/src/project/mod.rs` 510-516),
`CargoManifest::dependency_names` (`cargo_manifest.rs` 64-84: all dependency
tables, keys with `-` -> `_`, a `package =` rename by its key).

Existing tests that may assert an exact `IMPORTS` set and contain an inline
external path must be checked, not loosened blindly:
`plugins/rust/src/extractor/tests/block_imports.rs` (`imported_by_c` compares
whole lists), `glob_paths.rs`, `module_paths.rs`,
`core/tests/it/rust_block_use_imports.rs`, and the conformance expectations
(`plugins/rust/conformance/expect.toml`; its sources have no `std::`/`serde`
paths today).

### Behaviours the tests must pin

In `plugins/rust/src/extractor/tests/block_imports.rs` (crate harness with a
`Cargo.toml`, as `glob_paths.rs` 143-170 builds one):

1. A body calling `serde_json::to_string(x)` with `serde_json` in
   `[dependencies]` and no `use` draws one `IMPORTS` edge onto the
   `external_module` `serde_json`; the same for a dev-dependency.
2. `std::mem::take(&mut v)` and `core::mem::swap(..)` draw an edge onto `std` /
   `core` with no Cargo entry.
3. The macro shapes: `serde_json::json!({..})` (macro's own path) and
   `format!("{}", serde_json::to_string(&x)?)` (path in macro arguments) each
   draw the `serde_json` edge.
4. No edge for a root that is not a known crate: `nodep::f()` (not in
   `Cargo.toml`), `u32::MAX`, and in a module with `use crate::a::*;` a
   glob-reached project module `schema::f()` (no `schema` crate row; the
   existing open-site behaviour is unchanged).
5. A file that both `use`s `serde_json` and names it inline three times has
   exactly one `IMPORTS` edge and one `external_module` node for it
   (pre-existing SDK dedupe; pinned here because the new path is a second
   writer of the same edge).
6. End to end in `core/tests/it/rust_block_use_imports.rs` (MCP server):
   `get_dependencies` Outgoing for a file whose only mention of a dependency is
   inline lists that crate's row.

### Controls (revert the code, never the test)

- C1: restore the `Container`-only `let ... else { return }` in `path_import`
  -> behaviours 1, 2, 3, 6 fail.
- C2: drop the known-crate gate (emit for every `ExternalCrate`) -> behaviour
  4 fails.
- C3: remove the sysroot names from the gate (Cargo dependencies only) ->
  behaviour 2 fails, 1 passes; tells option C from option B.

Behaviour 5 has no control of its own: it pins SDK dedupe this task does not
change.

Two test binaries (plugin lib, core `it`); C1 touches both, C2/C3 only the
plugin lib.

## 6. Owner decisions

Owner decisions (2026-12-18): D1 "Да, показывать (Recommended)", D2 "Да, как
любую библиотеку (Recommended)"; option C approved.

**D1. Should "what does this file depend on" list a library the file uses
only by its full name?** Today, if a file writes `serde_json::to_string(x)`
without a `use serde_json` line at the top, asking g-mesh for that file's
dependencies does not mention `serde_json` at all; the answer even carries a
note warning that such cases are missing. On g-mesh's own code this hides 426
file-to-library dependencies (about two in three of the ones written this
way), mostly `tempfile` and `serde_json` in tests.

- Yes, list them (Recommended). Benefit: the dependency list matches what the
  file actually uses; an agent no longer has to grep for `crate_name::` to be
  sure, and the warning in the answer gets shorter. Risk: ~1 more row per
  affected file (312 of 527 files gain rows, at most 5 in one file); an agent
  that only wants project files sees more library rows to skip, as it already
  does for libraries imported with `use`.
- No, keep it as is and document. Benefit: nothing changes, no work. Risk:
  answers stay incomplete in a way agents must remember and grep around.

**D2. Should the standard library (`std`) count too?** Nearly every file
already shows `std` because of its `use std::...` lines; only 27 files write
`std::` paths without such a line.

- Yes, treat `std`/`core`/`alloc` like any other library (Recommended).
  Benefit: whether `std` appears no longer depends on how the code is
  written; costs 27 rows on this repo. Risk: one more row a reader may find
  obvious.
- No, only third-party libraries. Benefit: 27 fewer rows. Risk: `std` shows
  up for some files and not others for a reason invisible to the reader.
