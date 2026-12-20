# 0047. A container scope is resolved through an ancestor's re-export when the plugin sends its segments

## Status
Accepted 2026-12-20 (GM-774, owner decisions "A и B2 в этой задаче", D1 "В
GM-774, после A", D2 "Python — задача в бэклог"). Design and measurements:
[`GM-774-B2-scope-through-reexport.md`](../design/GM-774-B2-scope-through-reexport.md).

## Context
A Rust crate that re-exports a module of another crate (`pub use
g_mesh_index::{storage};` in `g_mesh`) lets its users write
`g_mesh::storage::schema::f()`. The Rust plugin addresses that call at
container `g_mesh::storage::schema`, which no node lives in: the real module
is `g_mesh_index::storage::schema`. The linker looked the scope up whole and
found nothing, so `find_callers` missed every such call (about a quarter of
the Rust plugin's cross-module usages in g-mesh itself). The plugin cannot
fix it alone: it sees one file, and the re-export lives in another crate.
Core cannot split the scope key on `::` either (ADR 0015).

## Decision
- A placeholder target may carry `scopePath`: the segments of its container
  scope, joining back to it. A plugin that sends it promises that a child
  module's key is its parent's key, the segment's separator and its name.
  Only the Rust plugin sends it; absent means the old behaviour.
- When a placeholder finds nothing in its scope and carries a `scopePath`,
  core takes the deepest prefix of the path that holds a node and resolves
  each remaining segment to exactly one module: a child module if it holds a
  node or its parent declares it, otherwise through the current module's re-export rows (visibility,
  named-over-glob shadowing and chains as in the re-export walk; one shared
  budget of `MAX_REEXPORT_DEPTH` hops and one visited set). It then links
  from that module, where a `qualifiedName` key's head may be declared by the
  module itself.
- A named re-export row whose key is `*` (`pub use krate as x;`) means
  "this name is that module": the resolver steps into it, the name walk
  never follows it, and it shadows globs only in a path segment, never for a
  name walk.
- The linker keeps a derived table `scope_aliases` (each container scope a
  placeholder with a `scopePath` waits at, and the containers it resolves to
  for any requester, none while it holds a node itself), so `link_diff` can wake the
  placeholders of a scope whose meaning changed and map a declaration added
  in the resolved module onto the alias scope where its users wait.

## Consequences
- Schema "18" and indexer version "5": every existing index is rebuilt once.
- A wrong link where there was none is the new risk, held off by the
  exactly-one rule per segment, visibility, and the usual checks at the end.
- Not covered: a re-export row whose own target is an alias scope, `IMPORTS`
  edges onto an alias scope, and Python packages (a follow-up after measuring
  a Python project). A re-export row's visibility narrowing wakes nothing
  until the next `link_all`, like a declaration's.
