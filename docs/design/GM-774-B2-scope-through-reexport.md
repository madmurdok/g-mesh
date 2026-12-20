# GM-774 B2: core resolves a missing container scope through an ancestor's re-export

Status: design (slice S7), 2026-12-20. Owner decision 2026-12-20: "A и B2 в
этой задаче" (cause B is fixed in GM-774 by option B2, not B1).
Diagnosis and the cause-B shape: [GM-774-cross-crate-reexport-callers.md](GM-774-cross-crate-reexport-callers.md),
"Cause B" and "B2". Context: [ADR 0015](../adr/0015-qualified-name-segments.md)
(core never parses separators), [ADR 0020](../adr/0020-named-reexport-shadows-glob.md),
[ADR 0008](../adr/0008-workspace-reindex-staging-swap.md) (language swap),
`core-index/src/link/symbol_links.rs` module doc.

## The shape, and how much of it there is

```rust
// core/src/lib.rs:9
pub use g_mesh_index::{.., storage};
// core/src/daemon/semantic.rs
use crate::storage::schema;
schema::record_language_semantic_pass_failure(conn, language, reason)
// core-index/src/storage/schema.rs:930
pub use super::state::{.., semantic::*};
```

The Rust plugin addresses the call at container `g_mesh::storage::schema`,
name `record_language_semantic_pass_failure`. No container has that key:
`g_mesh::storage` is only a re-export row in container `g_mesh` (published
`storage`, target container `g_mesh_index`, name `storage`). The real module
is `g_mesh_index::storage::schema`, whose `*` row onto
`g_mesh_index::storage::state::semantic` already finishes today's walk.

Measured on the main checkout's index (release 4.40.0, a copy of
`~/.g-mesh/projects/0b7d26cfd686bc73/index.db`; script kept at
`~/Projects/ClaudeProjects/.data/g-mesh/GM-774/b2sim.py`, which replays the
resolver step below in Python over the `containers`, `nodes` and
`placeholder_targets` rows):

| Rust `pending_symbol` placeholders with a container scope | count |
|---|---|
| all | 11,930 |
| scope holds no node (not a container, no re-export) | **4,216** (173 distinct scopes) |
| of those, the scope resolves through B2 as designed here | **2,873** |
| of those with a `name` key, the name is then found (declared, or through a re-export row of the resolved module) | 1,680 (the rest are `qualifiedName` keys, `T::m`) |
| still unresolved after B2 | 1,343: 563 at `g_mesh_plugin_sdk::wire`, ~370 under `g_mesh::embedding`, ~60 `orphan:` test scopes, a tail |

The 563 and ~370 are crates re-exported **under another name**
(`pub use g_mesh_wire as wire;`, `pub use g_mesh_embed as embedding;`). The
plugin emits no re-export row for those at all: it is the empty-prefix `use`
branch of cause A. Covering them is decision D1 below.

So B2 is not one function's callers: about a quarter of the Rust plugin's
cross-module usages in this repo hang on scopes like this. It also covers
this note's own subject: `find_references(PlaceholderTarget.key_path)`
lists 19 unlinked usages, among them `core/src/ingest/` ones written
through `g_mesh::protocol::types`, which is `pub use g_mesh_base::{.., protocol}`.

## Design in brief

1. **Wire.** `PlaceholderTarget` gains an optional `scopePath`: the
   segments of a container scope, joining back to `scope` exactly, like
   `keyPath` does for a key. Absent means today's behaviour.
2. **Storage.** `placeholder_targets.scopePath` (encoded like `keyPath`)
   and a small derived table `scope_aliases` the linker keeps for its
   incremental triggers. Schema "18", indexer version "5": one re-walk per
   existing index.
3. **Resolver.** When a placeholder finds nothing in its scope and carries
   a `scopePath`, core takes the deepest prefix of the path that is a
   container and resolves each remaining segment: a child module if the
   container has one, otherwise through that container's re-export rows to
   a module (chains allowed), and links from the module it ends at. Exactly
   one module per segment, the shared re-export depth cap, the visited set,
   the existing re-export visibility rule.
4. **Incremental.** Two new `link_diff` triggers: a re-export, delete or new
   container re-resolves the known alias scopes and wakes those whose answer
   changed; a declaration seeded in a resolved module also wakes the
   placeholders waiting at its alias scopes.
5. **Plugins.** Rust only: `container_target` fills `scope_path` from its
   own `::`-joined key. Python and TypeScript stay out (below).

## 1. Wire

`wire/src/lib.rs` `PlaceholderTarget` (`:171-194`):

```rust
/// The segments of a container scope, joining back to `scope` exactly (see
/// [`QualifiedPath`]). Lets core resolve a scope that is no container in the
/// index through an ancestor's re-export (a module re-exported from another
/// crate). Absent for a file scope, for a single-segment scope, and for a
/// plugin that sends no paths; core then looks the scope up whole, as before.
/// A plugin that sends it promises that a child module's container key is its
/// parent's key, the segment's separator, and the module's name.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub scope_path: Option<QualifiedPath>,
```

- `PlaceholderTarget::check_scope_path()` beside `check_key_path`
  (`:495-505`): `Ok` without a path; with one, the scope must be
  `TargetScope::Container(key)` and `path.check_joins_to(key)`. New
  `PathError` variants `ScopePathOnFileScope` (and reuse the join error).
- **Compatibility.** Additive and optional, so `CURRENT_PROTOCOL_VERSION`
  stays `2`, as it did for `keyPath` and `alsoScopes`. An older plugin, the
  Go plugin, the TS and Python plugins and the semantic bridge
  (`plugins/sdk-lsp/src/bridge/answers.rs` `address_of`, whose engine
  answers name a real scope) send none: `scope_path: None` reaches the
  resolver, which never takes the new step, so their output is
  byte-identical to today.
- **The join promise** (last sentence of the doc comment) is the only new
  contract: core builds a child key as `parent + sep + name` from the
  segment's own separator, the same way `Resolver::through_head` already
  builds `head.qualifiedName + sep + member`. Core still splits no string
  (ADR 0015): every segment and separator comes from the plugin. Rust's
  `ModuleCtx::child` keys modules exactly this way.
- Every `PlaceholderTarget { .. }` literal gains `scope_path: None`
  (mechanical; the sites are the `key_path: None` ones listed under the
  g-mesh calls below, plus test helpers).
- `core-base/src/protocol/conformance.rs`: `scope_path_violation(node)` next
  to `also_scopes_violation` (`:107`), wired into `node_shape_violations`
  (`:76`), so a plugin's bulk-output conformance test catches a path that does
  not join.

## 2. Storage

A `scopePath` cannot be derived from `scope`: that is splitting a key on a
separator, which ADR 0015 forbids core to do. So it is stored.

- `placeholder_targets.scopePath TEXT` (`core-index/src/storage/schema.rs:398-411`),
  encoded with `model::qualified_path::encode`; NULL for a file scope and for a
  plugin that sends none.
- New derived table, written only by the linker (section 4 says why it is
  needed):

  ```sql
  -- A container scope some placeholder with a scopePath waits at, with the
  -- containers it resolves to through re-exports for any requester
  -- (resolved = '' when it holds a node itself or resolves to none). Written by the symbol linker
  -- only; link_all rebuilds it. Read by link_diff's alias triggers.
  CREATE TABLE IF NOT EXISTS scope_aliases (
      language  TEXT NOT NULL,
      scope     TEXT NOT NULL,
      scopePath TEXT NOT NULL,
      resolved  TEXT NOT NULL,
      PRIMARY KEY (language, scope, resolved)
  );
  CREATE INDEX IF NOT EXISTS idx_scope_aliases_resolved ON scope_aliases(language, resolved);
  ```

  Rows are keyed by scope, not by placeholder node, so no delete path in
  `storage::write` has to clean them (foreign keys are off in production, a
  node-keyed row would orphan). A row whose scope lost its last placeholder
  is harmless (one extra re-resolution per trigger) and goes at the next
  `link_all`.
- **Migration rules here** (schema.rs `CURRENT_SCHEMA_VERSION` doc, ADR 0021
  "Migration"): no migration framework; a DDL change bumps the version and an
  existing index is wiped and re-walked. A table may be added without a bump
  only when an empty one is harmless. Neither holds: the column changes
  `placeholder_targets`, and an empty `scope_aliases` would make `link_diff`
  miss wakes until the next `link_all`. So `CURRENT_SCHEMA_VERSION` "17" ->
  "18", with a doc line ("18" adds `placeholder_targets.scopePath` and
  `scope_aliases`; an existing index holds neither, so its alias scopes
  would stay unlinked; it is rebuilt).
- `CURRENT_INDEXER_VERSION` "4" -> "5" as well: the linker now produces
  different edges for the same tree (that constant's own rule). The Rust
  plugin's fingerprint changes anyway, but core's half is what the rule binds.
- Writers and copiers of `placeholder_targets` follow:
  `storage::write::write_diff` insert (`write.rs:306-325`),
  `language_swap` `TARGET_COLUMNS` (`language_swap.rs:65`, so a
  scopePath-only change re-swaps a placeholder, as `keyPath` does), and the
  `wipe` DROP list (`schema.rs:904-912`) gains `scope_aliases`.
- **Language swap** (ADR 0008): staging is walked and linked, so it holds
  its own `scope_aliases` rows. `swap_attached` (`language_swap.rs:470`)
  replaces live's rows of that language with staging's, wholesale, in the
  swap transaction (`DELETE ... WHERE language = ?`, then `INSERT ... SELECT`
  from staging). Rows are per language and a Rust scope resolves only
  through Rust rows, so the other languages' rows are untouched.
- Records: `PlaceholderTargetRecord` (`core-index/src/model/records.rs:33-48`)
  gains `scope_path: Option<QualifiedPath>`; `core/src/ingest/convert.rs`
  `to_node_record` (`:82`) checks it like `keyPath` (`check_scope_path`,
  warning `"scopePath"` and dropping the path on error, the node kept) and
  `to_placeholder_target_record` (`:166`) carries it.

## 3. Resolver

### The step

`Placeholder` (`symbol_links.rs:542`) gains `scope_path:
Option<QualifiedPath>`; `PLACEHOLDER_SELECT` (`:555`) selects `t.scopePath`;
`placeholder_from_row` (`:567`) decodes it (undecodable reads as absent, as
for `keyPath`).

`Resolver::resolve` (`:1520`) becomes:

1. `walk(scope, key)`; if empty and the key is a `qualifiedName` with a
   `keyPath`, `through_head` (both unchanged).
2. If still empty, the scope is a `Container`, and `scope_path` is present:
   `rebase(scope, scope_path, requester)`. `Some(module)`:
   - `walk(module, key)` with a fresh `MAX_REEXPORT_DEPTH`;
   - if empty, the key is a `qualifiedName` and `keyPath` has at least two
     segments: the head walk of `through_head` from `module`, **accepting a
     head at depth 0**. The plugin built the key's module prefix from the
     alias path (`embedding::model::T::m` for a real `model::T::m` in crate
     `g_mesh_embed`), so the exact lookup cannot be trusted to match, and a
     head the resolved module declares itself is the normal case here. The
     member is then looked up as today: `head.qualifiedName + sep + name` in
     the head's scope, ordinary kind filter and exactly-one rule.
   `None`: no candidates (missing edge).

`through_head` (`:1737`) is split into the head walk with a `min_depth`
parameter (1 for its current caller, 0 for the rebased one) so both paths
share one implementation.

`Resolver::rebase(scope, path, requester) -> Option<String>` (new; memoized
per `(scope, requester)` like `provides`):

1. **Start.** The deepest proper prefix of `path` that exists in the
   requester's language. "Exists" is `SELECT 1 FROM nodes WHERE language = ?1
   AND container = ?2 LIMIT 1` (`idx_nodes_container`), memoized: true for a
   container with members *and* for a module that holds only re-exports,
   which has no `containers` row (re-exports are not members). If the whole
   scope exists, return `None`: today's walk already answered, nothing is
   rebased. If no prefix exists (an `orphan:` scope, a crate with no node),
   `None`.
2. **Each remaining segment** `s` (name and separator) from current module
   `C`, until the path ends:
   - **child:** `C + s.sep + s.name` exists, or `C` declares a `Module`
     node of that qualifiedName (`mod s;` whose file is not indexed) -> it
     is the new `C`. A local `mod` shadows a glob import in Rust, so a
     declared module is never rebased through `C`'s rows;
   - **re-export:** otherwise `binding_hops(Container C, s.name, requester,
     budget)` (the existing function: the requester-visibility check of
     `container(..)` rows, named rows shadowing globs per ADR 0020, Python's
     later-binding rule). In a path segment a named row keyed `*` (`pub use
     krate as x;`) shadows globs like any named row; in a name walk it does
     not, since Rust keeps a crate alias apart from an item of the same name
     a glob brings. Each hop to `(Container K, Name n)` names the
     module `K + s.sep + n` if that exists; if not, that `(K, n)` is followed
     the same way (a chain: `pub use a::x;` where `a::x` is itself `pub use
     b::x;`). A hop to a file scope, or under a `qualifiedName` key, is
     skipped. A glob row (`pub use g_mesh_index::*;`) passes `s.name`
     through, as in the walk;
   - **exactly one** module must come out of the segment; none or several
     (two `#[cfg]` arms re-exporting different modules) return `None`.
3. Return the last `C`.

**Depth cap.** One budget of `MAX_REEXPORT_DEPTH` (8) re-export hops for
the whole `rebase`, shared across segments; a child step costs none. The
link walk after it gets its own full budget, so one lookup is bounded by
16 hops plus the path's length. **Cycle guard:** one visited set of
`(Container, name)` steps across the whole `rebase`, so a cycle ends before
the cap.

**Visibility**, consistent with today's re-export walk (module doc,
"Which re-exports belong to a scope"):

- a re-export row of `container(..)` visibility is followed only by a
  requester in that container or below (`binding_hops` -> `sees`). A crate
  root's private `use other::storage;` thus serves `crate::storage::x` from
  any module of the crate and not from another crate, which is Rust's rule;
  `file` and `public` rows are followed by anyone;
- a module stepped into is not checked (`pub mod` vs `mod`): the plugin does
  not check it on its own paths either, and a private module behind a
  `pub use` does not compile;
- the declaration at the end is checked against the original requester, as
  always (a `pub(crate)` item of `g_mesh_index` stays invisible from
  `g_mesh`).

**Union mode** for the triggers: `rebase_all(scope, path) -> BTreeSet<String>`
runs the same step with no requester: the named-over-glob shadowing applied
(it does not depend on the requester, and without it a named row that leads
nowhere, added beside a glob, would leave the set unchanged while every
requester's answer goes), then every remaining row followed whatever its
visibility, every module kept rather than requiring one. A segment that
resolves to nothing makes the whole set empty, never the prefix reached so
far. It is what `scope_aliases.resolved` stores: the containers a scope can
mean for *some* requester. Over-inclusive by design, like every `link_diff`
trigger.

`link` (`:1280`) collects, per pass, every container scope with a
`scopePath` it decided a placeholder at, whether it holds a node or not, and
before the savepoint commits writes their `rebase_all` rows, replacing that
scope's old rows (a scope that holds a node gets one `''` row). Keeping the
scopes that hold a node is what lets trigger 8 see a local module replaced
by a re-export: its row goes from `''` to the re-exported module, and the
placeholders there (linked to the deleted module's items, or unresolved
because the local module lacked the name) wake. `link_all` (`:679`) deletes every `scope_aliases` row first,
inside the same savepoint.

### What it does not do (stated, not silent)

- **A re-export row whose own target is an alias scope** (`use
  crate::storage::schema::Foo;` read back through a sibling's `use
  super::*`): `hops` still skips a target scope that holds no node. 657 of
  2,027 Rust re-export rows here target a scope with no node, most of them
  external crates. Follow-up: the same `rebase` in `hops`, with the trigger
  below walking alias images up `republished_addresses`.
- **`IMPORTS` edges** onto `g_mesh::storage::schema` (`link::imports`,
  `get_dependencies`) stay unresolved: that pass reads `(scopeKind, scope)`
  only. Follow-up.
- **A crate re-exported under another name** (`pub use g_mesh_wire as
  wire;`): no row exists to walk. Decision D1.

## 4. Incremental linking

Today's triggers (`link_diff`, `:757`, "Seven things") watch *names in
scopes*. Two things now change what a placeholder means without touching
its scope or its name, and neither reaches it today:

- the meaning of the scope itself changes: the `pub use g_mesh_index::{storage}`
  row in `g_mesh` is added, removed or retargeted, a module on the chain
  appears or empties;
- a declaration appears in the *resolved* module: `seeds` and
  `republished_addresses` produce `(Container g_mesh_index::storage::schema,
  name)`, while the placeholder waits at `g_mesh::storage::schema`, an
  address nothing maps it to.

Both need to know which alias scopes exist and what they resolve to
*before* the diff; that is what `scope_aliases` is for.

**Trigger 8: alias scopes re-resolved.** Fires when the diff upserts a
re-export node (`is_reexport`), deletes any node (`delete_node_ids`
non-empty: a node's kind is gone by then, and an emptied module or a removed
row both arrive as deletes), or brings a container into existence (the same
`memberCount` test `requesters_below_new_containers` uses, factored out as
`new_containers(conn, diff)`). For every `scope_aliases` scope (all
languages; one row per distinct scope with a `scopePath`, and a scope that
holds a node costs one memoized indexed lookup), `rebase_all` is recomputed; a scope whose
set differs from its stored rows has its rows replaced, and every
placeholder at it (`placeholder_targets` by `idx_targets_scope`, scope kind
`container`, its language) joins `ids`. A woken placeholder is re-decided
in full, linked edges included (`edges.linkedFrom`), so a removed row
unlinks as well as an added one links.

**Trigger 9: alias images of addresses.** After trigger 8, and after
`republished_addresses` and the exact seeds are gathered, every address
`(Container{L, R}, key)` gains its images `(Container{L, S}, key)` for each
`scope_aliases` row `(L, S, R)` (`idx_scope_aliases_resolved`). The images go
to `waiting_on_a_head` and `waiting_placeholders` with the rest. So a
function added to `state::semantic` walks up the `*` row to
`(g_mesh_index::storage::schema, f)` (today's walk) and on to
`(g_mesh::storage::schema, f)` (the image), where the call waits. A member
added to a type `T` in the resolved module seeds `T` through
`heads_of_members`, whose image wakes the `qualifiedName` placeholders at
the alias scope whose head is `T`.

**Trigger 1** (a placeholder in the diff) needs nothing new: the placeholder
is linked, and `link` writes its scope's row if the scope is new.

**Order inside `link_diff`:** `seeds` + `heads_of_members` ->
`republished_addresses` -> **trigger 8** (re-resolve, wake, update rows) ->
**trigger 9** (images, read after trigger 8's updates) -> `waiting_on_a_head`
-> exact seeds -> `waiting_placeholders` -> edge targets ->
`requesters_below_new_containers` -> `link`.

**Not covered** (added to `link_diff`'s "Not covered" paragraph): a
re-export row's visibility narrowing (`pub use` -> private `use`, same
target) leaves `rebase_all`'s set unchanged, so it wakes nothing. It is the
gap the doc already lists for a declaration's visibility narrowing; `link_all`
heals it. `link_all_and_link_diff_agree_on_the_same_end_state` gains an
alias sequence (row added, declaration added, row removed) to hold the two
to the same edges.

**Cost.** Trigger 8 re-resolves every stored scope, a handful of memoized
indexed lookups for each alias scope (173 here) and one for each scope that
holds a node (every distinct Rust container scope with two or more segments
that a placeholder waits at), on diffs that touch a `use` line or delete a
node. Trigger 9 is one indexed probe per address. The verify slice
times `link_diff` on a `use`-line edit in this repo against the base
(`uptime` and `/usr/bin/time -p` recorded).

**Rejected: no table, wake every alias placeholder.** Trigger 8 without a
stored "before" cannot tell which scopes changed, so it would wake every
alias placeholder of the language (4,216 here, about a third of the Rust
container placeholders, growing with the project) on each such diff, and
trigger 9 would have to re-resolve all alias scopes on every diff to know
which module is whose image. The table keeps both proportional to the
number of distinct scopes with a `scopePath` (one cheap lookup for each that
holds a node), at the cost of one derived table.

## 5. Plugins

**Rust (in this task).** `container_target`
(`plugins/rust/src/extractor/emit.rs:247-255`) is the only builder of the
plugin's targets ("every target this plugin builds"). It sets
`scope_path` from its own key when the key has two or more `::` segments:
`QualifiedPath::root(first)` then `.child("::", seg)` for the rest. The
plugin owns its separator, so the split is its own business (ADR 0015 binds
core). Always-on rather than "only when the plugin cannot find the module in
its own project model": a scope that stops existing later (a local `mod`
replaced by a `pub use`) then needs no re-extraction of its users, and its
stored row (section 3, `link`) lets trigger 8 relink them, and the
cost is ~12k short TEXT values in this repo. Re-export rows built through
the same function carry it too; core ignores it there until the hop
follow-up. An `orphan:<path>::<fn>` scope gets a two-segment path whose
first segment holds nothing, which `rebase` answers `None`. `emit.rs` is
outside the files A1 edits (`decls.rs`, `keys.rs`, `model.rs`, `bodies.rs`),
so it does not conflict with cause A's work.

**Python: same shape, out of scope (recommended).** Python placeholders are
container-scoped too (380 in this repo) and a package's `__init__.py` that
does `from other_pkg import mod` makes `pkg.mod.f()` this exact shape. But
all 380 scopes here exist (simulation: 0 missing), so there is no evidence
and no fixture in this repo. Follow-up: measure on a Python corpus first;
emitting it is then one function (`plugins/python/src/extractor/emit.rs`'s
target builder) with no core change.

**TypeScript: not the same shape.** Its placeholders are file-scoped (51
here); `export * as NS from "./y"` records no row at all (imports.rs module
doc), and `rebase` is container-only. **Go**: packages, no re-exports.

## Decisions

### For the owner

**D1. Calls through a crate re-exported under another name.** g-mesh's own
code does this: the plugin SDK says `pub use g_mesh_wire as wire;`, so a
plugin writes `g_mesh_plugin_sdk::wire::EdgeKind`; core says `pub use
g_mesh_embed as embedding;`. Today the Rust plugin records nothing for such
a line, so even with B2 core has no row to follow, and about 930 usages in
this repo stay unresolved (563 through `wire`, ~370 through `embedding`),
about a third of what B2 alone leaves. Covering them means the Rust plugin
records that line as a re-export of the whole crate (a row whose target is
the crate itself), and core reads such a row as "this name is that module".

- **(a) Include it in GM-774, after cause A lands (recommended).** Benefit:
  B2 then resolves nearly every such scope in this repo (all but ~60
  test-file scopes and a tail of a few hundred). Risk: it edits the same
  plugin function cause A is changing now (`Declarer::use_leaf`'s
  empty-prefix branch), so it must wait for A's merge; one more test and one
  more control; ~1 extra day.
- **(b) A follow-up task.** Benefit: GM-774 stays smaller and closes on the
  `record_language_semantic_pass_failure` acceptance. Risk: `find_callers`
  keeps missing every call written as `sdk::wire::…` / `g_mesh::embedding::…`
  until then, and the answer still looks complete.

**D2. Python.** The same pattern can occur in Python packages, but not in
this repo (0 of 380 Python scopes are affected), so there is nothing to test
it on here.

- **(a) Rust only now, Python as a follow-up after measuring a Python
  project (recommended).** Benefit: no untested plugin change. Risk: a
  Python project with such re-exports keeps missing those callers for now.
- **(b) Python too, in this task.** Benefit: one release fixes both.
  Risk: a fixture built only from guesswork about real Python layouts; more
  tests and controls.

### Engineering choices made here (no owner input needed)

- `scope_aliases` table over "wake every alias placeholder" (section 4,
  "Rejected").
- Rust sends `scopePath` always, not only for scopes its project model lacks
  (section 5).
- One shared hop budget for `rebase`, separate from the link walk's.
- A `qualifiedName` key under a rebased scope goes through the head walk
  with depth 0 accepted (section 3), not the exact key.
- Re-export rows targeting an alias scope, and `IMPORTS` edges, are
  follow-ups (section 3, "What it does not do").

**D1 (a) detail, for the implement slice if chosen.** In `use_leaf`'s
empty-prefix branch, a `pub use krate as x;` (and `pub extern crate krate as
x;`) for a workspace crate emits `reexport(published: x, target:
container_target(krate, Name("*"), module), ..)`: a *named* row whose key is
`*`. Core reads a named row with key `*` as "the target scope is the module":
in `rebase` it names module `K` itself; in `hops` it is skipped for name walks
(today it would walk globs looking for a declaration named `*`, finding none);
in `republished_addresses` `by_key` it is excluded. No existing plugin
emits a named row with key `*` (Python's and Rust's `*` rows are published
`*`; TS records none for `export * as`), which a test asserts.

## Risks

- **A wrong link** where today there is none. Guarded by exactly-one per
  segment, the visibility rule, and the end declaration's usual checks. The
  one new assumption is the join promise (child key = parent + sep + name);
  a plugin that keys modules differently must not send `scopePath`.
- **Staleness after edits**: the triggers above; the visibility-narrowing gap
  is the existing one; `link_all` heals everything on the next re-walk.
- **Cost on save**: trigger 8 is proportional to distinct alias scopes;
  measured in verify.
- **Schema bump**: one cold re-walk per project on upgrade (5-8 min for
  g-mesh), the same as every bump since "2".
- **Semantic tier** (ADR 0029): it is shipped core's link result and asks
  only what core could not settle; B2 shrinks that set, it changes no
  contract.

## Edit map

Change (worktree line numbers):

| File | Function / item | Change |
|---|---|---|
| `wire/src/lib.rs:171-194` | `PlaceholderTarget` | `scope_path` field |
| `wire/src/lib.rs:495-505`, `PathError` (`:310-`) | `check_scope_path` | new, with its error variant |
| `core-base/src/protocol/conformance.rs:76,107` | `node_shape_violations`, new `scope_path_violation` | conformance check |
| `core-index/src/model/records.rs:33-48` | `PlaceholderTargetRecord` | `scope_path` |
| `core/src/ingest/convert.rs:82-147,166-194` | `to_node_record`, `to_placeholder_target_record` | check and carry |
| `core-index/src/storage/schema.rs:55-98,180,398-411,904-912` | version docs, `CURRENT_SCHEMA_VERSION` "18", `CURRENT_INDEXER_VERSION` "5", DDL, `wipe` | column, table, index, drop |
| `core-index/src/storage/write.rs:306-325` | `write_diff` target insert | `scopePath` |
| `core-index/src/storage/language_swap.rs:65,470-` | `TARGET_COLUMNS`, `swap_attached` | column; replace the language's `scope_aliases` rows |
| `core-index/src/link/symbol_links.rs:1-300` | module doc | "Scopes reached through a re-export" section; "What stays unresolved" first bullet narrowed; ADR link |
| `symbol_links.rs:542-599` | `Placeholder`, `PLACEHOLDER_SELECT`, `placeholder_from_row` | `scope_path` |
| `symbol_links.rs:679-691` | `link_all` | clear `scope_aliases` in the pass |
| `symbol_links.rs:757-796` | `link_diff` | triggers 8 and 9, doc's list and "Not covered" |
| `symbol_links.rs:1159-1256` | `requesters_below_new_containers` | factor out `new_containers` |
| `symbol_links.rs:1280-1369` | `link` | collect alias scopes, `refresh_scope_aliases` before commit |
| `symbol_links.rs:1433-1505` | `Resolver`, `new` | memo maps (`exists`, `rebased`), the exists statement |
| `symbol_links.rs:1520-1529` | `Resolver::resolve` | step 2 |
| `symbol_links.rs:1737-1770` | `through_head` | split out the head walk with `min_depth` |
| `symbol_links.rs` (new) | `Resolver::rebase`, `rebase_all`, `container_exists`; free fns `refresh_scope_aliases`, `alias_scopes_changed` (trigger 8), `alias_images` (trigger 9) | the step and the triggers |
| `plugins/rust/src/extractor/emit.rs:247-255` | `container_target` | fill `scope_path` |
| every `PlaceholderTarget {..}` / `PlaceholderTargetRecord {..}` literal | | `scope_path: None` (list below) |
| `docs/adr/` | new ADR "A container scope is resolved through an ancestor's re-export when the plugin sends its segments" | decision record; README row |

D1 (a) adds: `plugins/rust/src/extractor/decls.rs` `Declarer::use_leaf`
empty-prefix branch and `Declarer::extern_crate` (after A1's version of
them), `symbol_links.rs` `hops` (`:1956-2057`) and `republished_addresses`
(`:1030-1129`) for the named-`*` row.

Read for context: `Resolver::walk_capped` (`:1551`), `binding_hops`
(`:1628`), `sees` (`:2095`), `hops` (`:1956`), `waiting_on_a_head` (`:924`),
`waiting_placeholders`, `seeds` (`:819`), `heads_of_members`;
`storage::index_store::link_applied` (`index_store.rs:163`, the only
production caller of `link_diff`) and `IndexStore::link_all` (`:346`);
`graph::containers` module doc (members vs placeholders);
`plugins/rust/src/extractor/keys.rs` `resolve_module_path` (`:251-308`, how
the alias key is built; read only, A1 edits it).

`PlaceholderTarget` literals needing `scope_path: None` (from the
`key_path` references below): `plugins/sdk/src/graph.rs` (7),
`plugins/sdk/src/emit.rs:209`, `plugins/python/src/extractor/emit.rs:334`,
`plugins/typescript/src/extractor/keys.rs:125`, `wire/src/lib.rs:1333`,
`plugins/sdk-lsp/src/bridge/answers.rs` `address_of`, and the tests in
`plugins/sdk-lsp/src/bridge/tests.rs`, `wire/tests/go_corpus.rs`,
`plugins/sdk/tests/id_scheme.rs`, `plugins/sdk/toy/main.rs`,
`core/src/ingest/apply/tests.rs`. `PlaceholderTargetRecord` literals:
`link/imports.rs` tests (2), `symbol_links/tests.rs` `target`,
`index_store.rs` tests (3), `language_swap.rs` tests (2), `write.rs` tests
(2), `core/src/daemon/config_reindex/tests.rs`, `core/src/mcp/unlinked_tests.rs`.
The compiler lists any missed one.

## Tests to pin, each with its control

Unit tests in `core-index/src/link/symbol_links/tests.rs` (hand-built rows
through `apply_diff`, the existing `setup`/`target` helpers), shaped like
the repro: crate `app` with a root member and a re-export row `storage` ->
`(Container idx, Name storage)`; modules `idx::storage::schema` (a member,
plus a `*` row onto `idx::storage::state::semantic`) and
`idx::storage::state::semantic` with `pub fn record`; a placeholder at
`app::storage::schema` with `scopePath [app, ::storage, ::schema]`, key
`record`, requester `app::daemon`.

1. **Rebase links the repro shape**; the same through a glob row (`pub use
   idx::*;`) and through a two-row chain. **C1:** in `Resolver::resolve`,
   skip step 2 (return after `through_head`) -> unlinked.
2. Guard, no control: the same placeholder **without** `scopePath` stays
   unlinked (an older plugin, byte-identical behaviour); a placeholder whose
   scope exists but lacks the name is not rebased.
3. **Visibility:** the row is `container(app)` (a private `use`): requester
   `app::daemon` links, requester `other::x` does not. **C2:** in `rebase`,
   call `self.hops()` instead of `binding_hops` (the restricted row followed
   by anyone) -> `other::x` links.
4. **Ambiguity:** two rows in `app` publishing `storage` to different
   modules -> unlinked. **C3:** take the first module instead of requiring
   exactly one -> links.
5. **Shared cap:** a three-segment scope whose segments need 3 + 3 + 3 hops
   (9 total) stays unlinked; 3 + 3 + 2 links; a two-row cycle terminates
   unlinked. **C4:** give each segment a fresh `MAX_REEXPORT_DEPTH` budget ->
   the 9-hop scope links.
6. **`qualifiedName` key under a rebased scope**, module prefix differing
   (`emb::model::T::m` at `app::emb::model` -> real `T` in `embed::model`
   with qualifiedName `model::T`, member `model::T::m`) -> links to the
   member. **C5:** keep `min_depth` 1 on the rebased head walk -> unlinked.
7. **Trigger 8:** index holds the placeholder and modules without the
   `storage` row (unlinked); a `link_diff` adding the row links it; a second
   `link_diff` deleting the row unlinks it. **C6:** drop trigger 8 from
   `link_diff` -> stays unlinked after the add.
8. **Trigger 9:** index holds the row and the placeholder, `record` missing;
   a `link_diff` adding `record` to `state::semantic` links it; and a member
   `m` added to `T` (test 6's shape) links the `qualifiedName` placeholder.
   **C7:** drop `alias_images` from `link_diff` -> unlinked.
9. Extended guard, no new control: the alias sequence in
   `link_all_and_link_diff_agree_on_the_same_end_state`, and `link_all`
   clearing a stale `scope_aliases` row.

Rust plugin (`plugins/rust/src/extractor/tests.rs`):

10. `use crate::storage::schema; schema::f();` in a module whose crate has
    no `storage` module gives a placeholder whose `scopePath` joins to its
    scope (`check_scope_path() == Ok`) with three segments; a one-segment
    scope has none. **C8:** drop the `scope_path` assignment in
    `container_target` -> fails.

Storage and wire, guards with the sibling pattern (`keyPath`'s tests at
`write.rs:1160` and `language_swap.rs:1118`):

11. `a_placeholder_targets_scope_path_is_stored`; a scopePath-only change
    re-swaps; the swap replaces a language's `scope_aliases` rows; wire
    round-trip and `check_scope_path` errors (file scope, non-joining path);
    convert drops a bad path with a warning and keeps the node. **C9**
    (stated reason for a ninth: the swap is a copy path no linker test
    crosses): drop `scopePath` from `TARGET_COLUMNS` -> the re-swap test
    fails.

Acceptance, `core/tests/it/` (new file, `mod` line in `main.rs`), through
the real Rust plugin:

12. A two-crate workspace fixture mirroring the repro (`idx` with
    `storage/{schema,state/semantic}`, `schema.rs` `pub use
    super::state::semantic::*;`; `app` with `pub use idx::{storage};` and
    `mod daemon { use crate::storage::schema; fn f() {
    schema::record(); } }`): `find_references(record)` returns `daemon::f`,
    resolved, and an edit adding a second caller links incrementally.
    Control: C1 (same revert, grouped into its build).

The verify slice also checks the real repro on the worktree's own index:
`find_references(record_language_semantic_pass_failure)` lists the seven
`core/src` usages as results, not `unlinkedUsages`; and it times trigger 8
(section 4, "Cost").

## g-mesh calls behind this note

Index: main checkout (core code identical to this branch). `semanticTier`
was `absent` on every answer; none carried `hasMore`/`truncated`.

- `get_file_outline(core-index/src/link/symbol_links.rs)`, three pages: the
  map of `Resolver`, the triggers and their line ranges used above.
- `find_callers(Resolver::walk)` -> `Resolver::resolve`,
  `Resolver::through_head` (resolved; the page also listed 74 untyped-receiver
  calls in plugin files, all unrelated `walk` methods). The scope lookup's
  entry points: where step 2 goes.
- `find_callers(Resolver::declared)` -> `walk_capped`, `through_head`: the
  scope's candidate lookup has no other caller, so `rebase` adds the third.
- `find_callers(Resolver::hops)` -> `binding_hops` only: every re-export
  read goes through `binding_hops`, which is why `rebase` reuses it and
  inherits the visibility and shadowing rules.
- `find_callees(link_diff)`: ambiguous by name (three candidates), re-asked
  by id `8e68ae87…` -> `seeds`, `heads_of_members`, `republished_addresses`,
  `waiting_on_a_head`, `waiting_placeholders`,
  `requesters_below_new_containers`, `required_target_kind`, `is_placeholder`,
  `link`: the existing triggers section 4 slots into.
- `find_callers(link_diff)` by id -> `storage::index_store::link_applied`
  plus two tests: the only production caller.
- `find_references(PlaceholderTarget::key_path)`: "nothing is named" (the
  field's qualifiedName is `PlaceholderTarget.key_path`, with a dot);
  resolved with `find_definition(wire/src/lib.rs, 184:12)` -> id `adc1aed4…`,
  then `find_references` by id -> `check_key_path`, `bridge::answers::address_of`,
  bridge tests, `wire/tests/go_corpus.rs`, plus 19 unlinked usages in
  `core/src/ingest/apply/tests.rs`, `core/src/daemon/workspace_reindex.rs`,
  `plugins/sdk/toy/main.rs`, the Python/Rust/TS emitters and tests (some of
  them unlinked *because of* this cause: core reaches the wire types through
  `g_mesh::protocol`). Producers: plugin emitters and the semantic bridge;
  consumer: core convert -> record -> storage -> linker.
- `find_definition(core-index/src/model/records.rs, 43:12)` and
  `find_references` by id `49c9538c…` (`PlaceholderTargetRecord.key_path`)
  -> the record literals listed in the edit map (`link/imports.rs`,
  `symbol_links/tests.rs`, `index_store.rs`, `language_swap.rs`,
  `write.rs`), plus 3 unlinked in `core/src/ingest/convert.rs`,
  `config_reindex/tests.rs`, `unlinked_tests.rs`.
- grep, not g-mesh, for: the `keyPath` column's SQL sites
  (`write.rs`, `language_swap.rs`, `schema.rs`: SQL strings are not
  symbols), the ADR index's schema/migration rules, and the line numbers in
  the edit map.
