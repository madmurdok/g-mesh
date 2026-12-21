# GM-774: callers through a cross-crate `pub use` re-export are missing

Status: diagnosis (slice S1), 2026-12-20. Docs and probes only.
Context: [ADR 0020](../adr/0020-named-reexport-shadows-glob.md),
[GM-472 design](../architecture/gm-472-reexport-links.md) (owner decision 4),
[GM-479 design](../architecture/gm-479-use-super-private-imports.md),
`core-index/src/link/symbol_links.rs` module doc ("Re-export chains",
"What stays unresolved").

## Symptom (main checkout index, release 4.40.0)

- `find_callers(resolve::resolve)` (`plugins/sdk-lsp/src/resolve.rs:200`):
  `results: []`, one excluded reference in `plugins/sdk-lsp/src/lib.rs`, two
  unlinked usages in `core/src/mcp/front.rs` and `core/src/shim/router.rs`.
  The three real callers, `lsp::resolve(...)` in
  `plugins/{rust,python,typescript}/src/semantic.rs`, appear nowhere: not
  as results, not as excluded, not as unlinked. The excluded reference is
  the `pub use resolve::{.., resolve, ..}` row in `lib.rs` itself, not a call
  site (the ticket text reads it as the call sites).
- `find_references(record_language_semantic_pass_failure)`
  (`core-index/src/storage/state/semantic.rs:204`): `results: []`, seven
  unlinked usages in four `core/src` files.

These are **two different causes** in two different places. Neither is the
semantic pass: `semanticTier` is `absent` on both answers, and both fail in
the structural tier, which must answer on its own.

## Cause A: a crate alias (`use krate::{self as x}` / `use krate as x`) binds nothing

The call sites import the SDK crate under an alias:

```rust
// plugins/rust/src/semantic.rs:81
use g_mesh_plugin_sdk_lsp::{self as lsp, is_bare, Candidate, ...};
// :999
lsp::resolve(candidates, PROBE_BUDGET, "rust-analyzer", "...")
```

Index evidence (rows of `~/.g-mesh/projects/<main>/index.db`): the caller
`semantic::resolve` (rust plugin, id `824b9e94…`) has `REFERENCES` edges,
all resolved through the `lib.rs` re-export rows (`linkedFrom` set), to
`Candidate`, its four fields and `PROBE_BUDGET`; its `CALLS` edges go to
`semantic::candidates` and `Vec::new`. There is **no node and no edge** for
`lsp::resolve` at line 999. The same holds for `lsp::probe(...)` in
`plugins/rust/src/sandbox.rs:540` (caller `sandbox::seatbelt::preflight`)
and `lsp::uri(...)` in `plugins/python/src/semantic.rs:666`. By contrast
`is_bare(...)`, imported by name in the same `use`, is linked:
`find_callers(resolve::is_bare)` returns `semantic::candidates`. So the
cross-crate `pub use` linking in core works; what is missing is the call.

Where it is dropped, in the Rust plugin's per-file extractor:

1. `collect_use_leaves` → `push_path_leaf`
   (`plugins/rust/src/extractor/decls.rs:974-997`): the leaf `self` pops the
   prefix's last segment to become the name, so `g_mesh_plugin_sdk_lsp::{self
   as lsp}` becomes a leaf with **empty prefix**, name
   `g_mesh_plugin_sdk_lsp`, alias `lsp`. `use g_mesh_plugin_sdk_lsp as lsp;`
   gives the same leaf.
2. `Declarer::use_leaf` (`decls.rs:710-719`): an empty prefix is treated as a
   bare `use some_crate;`. It draws the `IMPORTS` edge and returns, **never
   calling `self.model.import(..)` for the alias**.
3. In the body, `Bodies::resolve_path` (`bodies.rs:1378-1424`) calls
   `resolve_module_path` (`keys.rs:251-312`) on `[lsp]`. `lsp` is not a
   workspace crate key, not a declared `mod`, and not in the module's
   imports, so rule 5 returns `PathTarget::ExternalCrate("lsp")`, and
   `resolve_path` returns `Bound::Nothing` (census reason
   `DottedExternal`): no placeholder, no edge, so no unlinked usage either.

`Import` (`model.rs:60-73`) cannot express the binding today:
`Import::Item { container, name }` is read by rule 4 as
`format!("{container}::{original}")`, and a crate root has no container
above it.

Probe (throwaway worktree, extractor unit test on a two-member workspace:
`sdk` with `mod resolve; pub use resolve::{resolve};`, `app` depending on
it; `CALLS` placeholders out of `app`'s `run`):

| `app/src/lib.rs` | placeholder |
|---|---|
| `sdk::resolve();` | `container sdk, name resolve` |
| `use sdk::resolve; resolve();` | `container sdk, name resolve` |
| `use sdk::{self}; sdk::resolve();` | `container sdk, name resolve` |
| `use sdk::{self as lsp}; lsp::resolve();` | **none** |
| `use sdk as lsp; lsp::resolve();` | **none** |

With a two-line patch binding the alias in `use_leaf` (as a module import
whose key is the crate root, rule 4 continuing from it) both alias rows give
`container sdk, name resolve`, the same as the full path, which core already
links through the `pub use` row. The probe worktree was removed.

This is the case GM-472's owner decision 4 put out of that task's scope as
"a plugin path-resolution question, not a linker one". It is.

## Cause B: a module re-exported across crates is a scope the index does not hold

```rust
// core/src/lib.rs:9
pub use g_mesh_index::{.., storage};
// core/src/daemon/semantic.rs:162, :580
use crate::storage::schema;
schema::record_language_semantic_pass_failure(conn, language, reason)
// core-index/src/storage/schema.rs:930
pub use super::state::{.., semantic::*};
```

The plugin does emit a placeholder here (id `2f24fe4a…`), addressed at

| scopeKind | scope | keyKind | key |
|---|---|---|---|
| container | `g_mesh::storage::schema` | name | `record_language_semantic_pass_failure` |

`g_mesh::storage::schema` is not a container: `g_mesh::storage` exists only
as a re-export row in container `g_mesh` (`storage` → container
`g_mesh_index`, name `storage`, visibility `file`). The real module is
`g_mesh_index::storage::schema`, which has the `*` row onto
`g_mesh_index::storage::state::semantic` that would finish the walk. Core's
linker looks a name up in the placeholder's scope and through *that scope's*
re-export rows; it never resolves the scope key itself through an ancestor's
re-export, and the module doc lists "the scope is not in the index" under
"What stays unresolved". The plugin cannot do it either: per-file
extraction sees `use crate::storage::schema;` in `daemon/semantic.rs`, and
`crate::storage` is bound by a `use` in another file (`lib.rs`), which
`ProjectContext` does not record (it holds the `mod` tree only,
`plugins/rust/src/project/module_tree.rs`).

A fix for A does not touch B, and a fix for B does not touch A.

## Fix options

### A1 (recommended for A): bind a crate alias in the plugin

Add `Import::Module { key: String }` ("`use` bound this name to the module
with this container key"). In `use_leaf`'s empty-prefix branch, when the leaf
has an alias and `resolve_module_path(&[Seg::Name(name)], ..)` is
`PathTarget::Container(key)`, record `model.import(module, alias,
Import::Module { key })`. In `resolve_module_path` rule 4, an
`Import::Module` continues from `key` as it stands. The other readers of
`lookup_import` keep their meaning: they match `Import::Item` (a type or a
value) and fall through on anything else; `resolve_bare` gets an explicit
`Import::Module => Bound::Nothing` arm (a module is not a value).
`extern crate krate as x;` (`Declarer::extern_crate`, `decls.rs:689-694`)
ignores its alias the same way and takes the same one-line binding.

- Benefit: plugin only, no core or protocol change, no re-index logic: the
  call becomes the ordinary placeholder `container g_mesh_plugin_sdk_lsp,
  name resolve`, which core already links through the `pub use` row (the
  `is_bare` path proves it). Fixes every `lsp::…` call in the workspace.
- Risk: low. A private `use` row is still emitted only for non-empty
  prefixes; an alias used as a glob root or a `pub use krate as x` seen from
  another crate (`other::x::f()`) is cause B's shape, not fixed here. An
  external crate alias (`use serde_json as sj;`) stays unbound (no workspace
  container), exactly as now.

### B1: the plugin records module re-exports in its project model

Extend `ProjectContext`'s scan (`module_tree.rs`, the regex-free masked
scanner) to record, per module, `use` items whose leaf names a module
(`pub use g_mesh_index::{storage}`), and canonicalize in
`resolve_module_path`: a key `M::x::rest` where `M::x` is such an alias is
rewritten to `<target>::rest` before it is returned. The placeholder is then
addressed at `g_mesh_index::storage::schema`, and core's existing glob walk
links it.

- Benefit: no core change; the `scope` the plugin sends is the real module,
  so every downstream reader (incremental link triggers, `get_dependencies`'
  `IMPORTS` edge onto the real container) is right too.
- Risk: medium-high. The scanner is deliberately not a parser and today only
  reads `mod` items; parsing `use` trees (groups, `self`, aliases) and
  resolving their targets needs a second pass over the finished module
  tree. Invalidation: `mod_signature`/`source_changed` must treat a changed
  module re-export as a resolution change, or files using the alias keep a
  stale scope until a full reindex.

### B2: core resolves a missing container scope through an ancestor's re-export

When a container-scope placeholder's scope is not a container, the plugin
also sends the scope's segments (a `scopePath`, like `keyPath`), and core
walks them: the deepest prefix that is a container, then each next segment
by name through that container's re-export rows to a module, continuing
from the module's container key.

- Benefit: language-neutral (a Python `import a.b as c; c.d.f()` or a TS
  namespace re-export has the same shape); one rule in the linker.
- Risk: high. A wire/protocol field and a schema column, a new step in
  `Resolver` with its own depth cap and visibility rules, and `link_diff`
  triggers for a re-export row that changes what a *scope* means (today's
  triggers watch names in scopes). The largest of the three by far.

## Recommendation

Ship **A1** in GM-774: it is the `find_callers(resolve::resolve)` half of the
acceptance, a small plugin change, and the direction GM-472 already chose.
Split cause B into its own task (B1 preferred over B2: it keeps core free of
another resolution step, and Rust is the only language showing it), unless
the owner wants both in this task.

## Edit map (A1)

Change:

- `plugins/rust/src/extractor/model.rs:60-73` `enum Import`: add `Module { key }`.
- `plugins/rust/src/extractor/model.rs:228-235` `impl ModuleNames for FileModel::imported`:
  either return the key for `Import::Module` through a new trait method, or
  change `imported` to return an enum; `keys.rs:215-222` `trait ModuleNames`
  and its test double `keys.rs:417-445` (`tests::Names`) follow.
- `plugins/rust/src/extractor/keys.rs:251-312` `resolve_module_path` rule 4:
  continue from an `Import::Module` key (no `looks_like_type` check: the
  binding is known to be a module).
- `plugins/rust/src/extractor/decls.rs:710-719` `Declarer::use_leaf`,
  empty-prefix branch: bind the alias.
- `plugins/rust/src/extractor/decls.rs:689-694` `Declarer::extern_crate`: bind
  `as` alias the same way.
- `plugins/rust/src/extractor/bodies.rs:1281-1300` (`resolve_bare`'s
  `lookup_import` match): explicit `Import::Module` arm, `Bound::Nothing`.

Read for context (callers of `resolve_module_path`, from g-mesh below):
`Bodies::resolve_written` (`bodies.rs:729`), `struct_address` (`:1076`),
`path_import` (`:1350`), `resolve_path` (`:1379`), `names_module` (`:1490`),
`resolve_type_qualified` (`:1506`), `block_use_imports` (`decls.rs:856`);
`glob_may_bind` / `glob_may_shadow_crate` (`bodies.rs:1438-1456`, they test
`lookup_import(..).is_none()`, which an alias now makes `Some`: correct, an
alias is not a glob-provided name). `block_use_imports` binds nothing by
design (block-scoped `use`), so a fn-local `use krate as x;` stays unbound:
leave it, note it.

## Tests to pin (A1), each with its control

1. Extractor, two-member workspace (`sdk` with `mod resolve; pub use
   resolve::{resolve};`, `app` depending on it):
   `use sdk::{self as lsp}; lsp::resolve();` gives a `CALLS` placeholder
   `container sdk, name resolve`. Control: drop the `model.import` call in
   `use_leaf`'s empty-prefix branch → no placeholder.
2. Same for `use sdk as lsp;` (one test with both files, or a loop). Same
   control.
3. `extern crate sdk as lsp;` the same. Control: drop the binding in
   `extern_crate`.
4. Core-level (`core/tests/it/`, a two-crate fixture through the real
   linker): `find_callers` on the `sdk` declaration returns the `app`
   caller, resolved. Control: the revert in 1. This is the acceptance test.
5. Guard, no control needed: bare `lsp` used as a value
   (`let f = lsp;` is not Rust, so `lsp::CONST` / a type path
   `lsp::Candidate { .. }`) keeps linking; and an external alias
   `use serde_json as sj; sj::to_string(x)` still produces no project edge.

## g-mesh calls this diagnosis relied on

- `find_callers(resolve::resolve)`, `find_references(record_language_semantic_pass_failure)`:
  the reproduction above.
- `find_callers(resolve::is_bare)`, `find_callers(resolve::probe)`: the
  named-import control (linked) and the second alias call site (missing).
- `find_callees(semantic::resolve)` (ambiguous by name, three candidates;
  re-asked by id `824b9e94…`): the caller has no `CALLS` to the SDK.
- `search_code("resolve a name through a scope's re-export rows")`: found
  `Resolver::hops`, the `symbol_links` module and the GM-472 extractor test
  - where `pub use` becomes a `reexport` node is `Declarer::use_leaf` /
  `Declarer::reexport` (`decls.rs:710-818`).
- `find_callers(resolve_module_path)`: 9 callers (6 in `bodies.rs`, 3 in
  `decls.rs`), listed in the edit map.
- `find_callers(FileModel::import)` (ambiguous, re-asked by id): the only
  writer of a module's imports is `Declarer::use_leaf`.
- `find_implementations(ModuleNames)`: `FileModel` and the test double
  `keys::tests::Names`.
- `find_callers(Resolver::walk)`: `Resolver::resolve` and
  `Resolver::through_head`, the two linker entry points cause B never
  reaches (its scope is absent before any walk).
- `get_file_outline(core-index/src/link/symbol_links.rs)`.

g-mesh's own bug showed in the reproduction: the three real callers are
absent even from `unlinkedUsages`, because the plugin emits nothing for
them; so the page looks complete when it is not.
