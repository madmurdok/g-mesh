# GM-793: GDScript receiver typing through member chains and overrides

Status: design (S1). No production or test change in this slice. Line numbers
are 1-based at `4eb2cf48` (release-4.44.0, version bump). Target project:
`lovecraft-td` (read only). Measurement data from GM-755/S22:
`.data/g-mesh/GM-755/e2e/` (`out_lt.jsonl`, the run-1 index
`home/projects/441cf36ce8bf8cb7/index.db`, `tools/analyze.py`).

## 0. Summary

The 25 misses of GM-755's `find_callers` sample (215 of 240) are not what the
results doc says they are. Member chains already resolve: all 13
`view.grid.cell_at(...)`-style sites have a `CALLS` edge today, onto
`GridTopology.cell_at`, the abstract method the chain's static type declares.
The sample asked for the override `HexGrid.cell_at`, whose page already names
`GridTopology.cell_at` in its `overrides` field (GM-502); the harness did not
follow it. Only **3 of the 25 are plugin misses**, from two causes the
plugin can fix:

- a **tree-sitter-gdscript precedence quirk**: in `a or m.grid.neighbours(c)`
  the grammar hangs `.neighbours(c)` on the whole `a or m.grid`
  expression, so the call has no typed receiver (2 sites; ~185 lines of
  lovecraft-td have the shape `<operator> a.b.c(`);
- **subscripts of typed arrays** are not typed: `var t := d.hook_traits[i]`
  with `hook_traits: Array[EnemyTrait]` leaves `t` untyped (1 site, the
  `EnemyTrait.on_tick` "virtual hook" miss, which is not a dispatch miss).

The other 22 are measurement artefacts (3 string literals, 1 site that calls
the override itself) or calls through a base-typed receiver (18), which
g-mesh by design binds to the base member and discloses through `overrides`
(section 2.3, owner question Q1).

## 1. The 25 misses, classified

Each site was checked against the lovecraft-td source and against the run-1
index (the `CALLS` edges out of the enclosing function). The full list came
from `analyze.py` with the 5-example cap removed.

| class | sites | cause | edge today |
|---|---:|---|---|
| A. string literal | 3 | `tests/architecture_guard_test.gd:406` (counted for `GridTopology.neighbours` and for `SquareGrid.distance`), `:453` (`GridFactory.make`): code samples inside strings | none, correctly |
| B. operator-chain quirk | 2 | `tests/map_sheet_test.gd:145` `c == cliff or m.grid.neighbours(c).has(cliff)`; `tests/map_edit_test.gd:324` `near or n == c or e.grid.neighbours(c).has(n)` | `REFERENCES GenMap.grid` / `map_edit.gd.grid` only; no `CALLS` |
| C. typed-array subscript | 1 | `sim/core/systems/trait_system.gd:53` `t.on_tick(...)` after `var t := d.hook_traits[i]` (`EnemyDef.hook_traits: Array[EnemyTrait]`); `e` (loop over `Array[SimEnemy]`) and `d := e.def` are typed today | none (`t` untyped) |
| D. constructor receiver, override target | 1 | `tests/barricade_variants_test.gd:106` `HexGrid.new(10, 10).neighbours(c)`: statically `HexGrid.neighbours`, not a call of the base `GridTopology.neighbours` (the harness labelled it "chain") | `CALLS HexGrid.neighbours`, correct |
| E. base-typed receiver, override sampled | 18 | every `.grid` is declared `GridTopology` (`BoardView`, `GenMap`, `MapDef`, `map_edit.gd`, ...), and `cell_at`/`distance` are `@abstract` there. `HexGrid.cell_at`: 13 chains (`fx_layer.gd:393, 421`, `tools/proto/map_sheet.gd:162`, `cell_pick_test.gd:46, 60, 72, 102`, `barricade_commands_test.gd:133`, `board_view_test.gd:411, 621`, `painted_lighthouse_test.gd:82` (inside a lambda), `flood_test_base.gd:177`, `trait_host.gd:31`) + 2 locals from chains (`flood_test_base.gd:186`, `barricade_system.gd:283`). `SquareGrid.distance`: 2 chains (`bot_barricade_policy_test.gd:243`, `bot_upgrade_test.gd:1048`) + 1 local (`bot_negative_cell_test.gd:157`, `var grid := _hex().map.grid`) | `CALLS GridTopology.cell_at` / `GridTopology.distance` from each enclosing function (all 18 checked in the index) |

Class E needs, and already has: inherited fields (`BoardLayer.view`), field
types in other files, own and inherited method return types (`line_sim()`,
`real_config()`, `_hex()`), `:=` locals from chains and calls, a
`const X := preload(...)` alias as a type (`MapEdit`), and lambda capture of
an enclosing local. The results doc's line "member-chain receivers produce no
CALLS edge (by design, `receiver_calls_structural = "unresolved"`)" is wrong:
that manifest key states how far receiver calls can be trusted, it does not
switch chains off. The measured pages of `HexGrid.cell_at` and
`SquareGrid.distance` carry `"overrides": [GridTopology.cell_at]` /
`[GridTopology.distance]` (`out_lt.jsonl`).

### 1.1 Harness defects found on the way

The re-measure (S5) fixes these in a copy of `analyze.py`; they change the
truth set, not g-mesh:

1. `@abstract func` lines are not recognised as declarations. So
   `GridTopology` "does not define" `neighbours`/`cell_at`/`distance`, and
   every `GridTopology`-typed site was excluded as "other class": 13 real
   `GridTopology.neighbours` sites (all 13 found today), and each
   `@abstract func` line was itself counted as a site.
2. String literals are scanned as code (class A).
3. `var g := C.f()` is typed `C` instead of `f`'s return type (one
   `GridFactory.make(...).neighbours` site excluded as class `GridFactory`;
   its real type is `GridTopology`).
4. A chain receiver is "untyped" and counted as truth for whatever class was
   sampled (classes D and E).

## 2. Design

### 2.1 What exists (no change)

`Bodies::chain` (`plugins/gdscript/src/extractor/bodies.rs` 395-441) types
each segment from the one before through `Resolver::member_of` /
`member_type` / `return_type` (`types.rs` 225-245, 323-339); `type_of`
(504-550) types `:=` values (identifier, attribute chain, parenthesised,
`as` cast, own-class call, `preload`); `for x in <Array[T]>` binds `x: T`
(`visit`, 248-269). The class table (`project/classes.rs`) already records
field types, constant types, inferred member types
(`TypeExpr::Return { receiver, method }`) and return types. **Nothing in
`classes.rs` changes.**

g-mesh calls who call which (g-mesh `find_callers`, main-checkout index;
the branch has no code change yet):

- `Resolver::member_type` <- `Resolver::lookup_at`, `Resolver::members_path`,
  `Bodies::chain` (by id `89124d53...`);
- `Resolver::return_type` <- `Resolver::resolve`, `Bodies::method_call`,
  `Bodies::type_of` (by id `4838a96d...`);
- `Resolver::member_of` <- `Bodies::signal_by_name`, `Bodies::chain`;
- `Resolver::lookup` <- `Bodies::identifier`;
- `Resolver::value_path` <- `Resolver::parent_at`, `resolve`, `written`.

A name-based first try (`Resolver.member_type`) returned semantic neighbours
only; re-querying by id or by the `extractor::types::Resolver::...` path
answered exactly.

### 2.2 Fix 1: the operator-chain quirk (class B)

tree-sitter-gdscript 6.1.0 parses (probed with a scratch binary on the
grammar the plugin pins):

```
a or m.g.f(c)         (attribute (binary_operator a (attribute m g)) (attribute_call f (c)))
a == m.g.f(c)         same shape;  a + m.g.f(c).h()  same, two lifted calls
not m.g.f(c).h()      (attribute (unary_operator (attribute m g)) (attribute_call f) (attribute_call h))
a or m.f(c).h()       (attribute (binary_operator a (attribute m (attribute_call f))) (attribute_call h))
a or g(c).h()         (binary_operator a (attribute (call g) (attribute_call h)))   -- correct
a if c else m.g.f(c)  correct;  await m.g.f(c)  correct;  (a or b).f()  parenthesised, correct
```

So whenever an operator's right operand is a chain that has a member before
a call, the grammar lifts the trailing segments out of the operator. In
GDScript attribute access and calls bind tighter than every operator, so the
true reading is always `left OP (right.segments...)`.

Rule, in `chain`: when the head is a `binary_operator` other than `as`, or a
`unary_operator`, the receiver of the first segment is the type of the
head's **rightmost operand** (descend `right` of a binary operator, the
only operand of a unary one, repeatedly while that is again such a node).
The head is still visited as today, so its own edges are drawn once
(`m.grid`'s reference, `m.f(c)`'s call); the operand is only typed
(`type_of`, draws nothing). The chain's result type, for the expression as a
whole, is `Typed::Other`: the operator's value is a bool or number (GDScript
has no operator overloading for scripts). This keeps
`var ok := a == m.g.f(c)` from typing `ok` as `f`'s return type, which would
draw false edges on `ok.x()`.

`as` is unchanged (its head already types as the cast, and
`(x as T).f()` parses parenthesised).

### 2.3 Fix 2: typed-array subscripts (class C)

- In `chain`, an `attribute_subscript` segment (`d.hook_traits[i]`, its
  first named child is the member name): look the member up as an
  `identifier` segment is (drawing its `REFERENCES` edge, which today is not
  drawn), then take the element: `Array(T)` gives `Class(T)`, anything else
  `unknown_or_other`.
- In `type_of`, a `subscript` node (`xs[i]`, `f()[0]`): the element of the
  subscripted value's type, same rule. This also covers a chain head
  (`xs[i].f()` parses as `attribute (subscript ...)`).
- One helper gives the element (`Typed::element`), used here and by the
  existing `for` loop arm (248-269), which does the same match inline today.

Dictionary and untyped-array subscripts stay `Unknown`/`Other`: no guessed
edges. Typed dictionaries (`Dictionary[K, V]`) are out of scope; `Ty` has no
variant for them and no sample site needs one.

### 2.4 The override rule (class E)

**How g-mesh treats virtual dispatch everywhere** (GM-502,
`docs/architecture/gm-502-override-callers-field.md`; `core-mcp/src/overrides.rs`
module doc; each `plugins/*/plugin.toml`): a receiver call binds to the
receiver's declared or inferred type, never to the run-time type. A call
through a base-typed receiver is an edge onto the base member only. An
override's caller page then carries `overrides`: the nearest base member(s)
it overrides, so the reader can ask `find_callers` on that base for the
calls that may dispatch to it. Every language does this: `member_overrides =
"by_name"` for GDScript, Go, Python and TypeScript (core walks
`SUPERTYPE_OF`), `"declared"` for Rust. No plugin emits edges onto
overrides, and no query merges base callers into an override's page.

The GDScript plugin already follows it, and lovecraft-td's pages show it.
Three ways to go (owner question Q1):

1. **Keep the rule (recommended).** No code. The re-measure counts a base
   call as reaching the override when the override's page names that base
   in `overrides` (one extra call). Same answer shape as the other four
   languages.
2. **An opt-in on `find_callers` that merges base callers into an override's
   page** (a core feature, every language with `member_overrides`). One call
   answers "who can reach this override", at the cost of rows that may never
   dispatch to it (a `GridTopology`-typed call holding a `SquareGrid` is
   listed for `HexGrid.cell_at`). A separate core task, not GM-793.
3. **The GDScript plugin draws an extra edge from each base call to every
   override.** Rejected here: it makes GDScript answer differently from the
   other languages, multiplies edges (42 base callers x 2 overrides for
   `neighbours`), breaks precision under the per-declaration reading, and
   needs a new re-selection rule (section 3.2).

Class D stays a non-caller of the base under every option: a
`HexGrid`-typed receiver dispatches to `HexGrid.neighbours` or a subclass of
`HexGrid`, never to `GridTopology.neighbours`.

## 3. Incremental re-selection

### 3.1 The closure covers the new paths

The closure is `ProjectContext::source_changed` -> `dependents`
(`plugins/gdscript/src/project/mod.rs` 294-327, 329-364): when a saved
script's class facts change (class name, `extends`, member names, member
types, return types), every script that, transitively, extends a selected
script, mentions a selected script's class or autoload name, or names its
path is re-extracted. Where it is called (g-mesh `find_callers`):
`ProjectContext::source_changed` (by id `7ad5c024...`, the name is
ambiguous with the Rust plugin's) <- `<GdExtractor as
Extractor>::source_changed` (`extractor/mod.rs` 79-87, the SDK hook; the
SDK's `run.rs` reaches it through the trait, listed as an untyped receiver
call) and `project::tests::changed`; `dependents` <- `source_changed` only;
`ProjectContext::mentioning` <- `facts::resolution_delta` (autoload changes)
only. The class table: `find_references(project::classes::ClassFacts)` ->
`scan_classes`, `Scanner::members`, `Scanner::enumerators`, `ScriptFacts`,
`ScriptFacts::class_facts` (the equality `source_changed` compares) and
`Resolver::class` (the only reader on the typing side).

Neither fix adds a new kind of type source:

- Fix 1 types the rightmost operand with the same `chain`/`type_of` rules as
  any chain; its dependencies are those chains' member and return types.
- Fix 2 adds one step, Array element type, read from a written
  `Array[T]` in the declaring script. A change to that annotation is a
  change of member type, so the declaring script's class facts change.

Each step of a receiver's type from script A to class B goes through a type
name written in some script that mentions B (or a `preload` path naming B's
script). So the chain of scripts from the changed declaration to the caller
is a chain of "mentions a selected class" links, and the closure walks it
transitively. Worked example (class C): changing
`var hook_traits: Array[EnemyTrait]` in `enemy_def.gd` changes `EnemyDef`'s
facts -> `sim_enemy.gd` (mentions `EnemyDef`) -> `sim_state.gd` (mentions
`SimEnemy`) -> `trait_system.gd` (mentions `SimState`). Class B:
`map_edit.gd`'s `grid` type changes -> `map_edit_test.gd` names its path in
`preload`. Return types (`line_sim() -> Simulation` in a base test class): the
caller extends the changed script, selected by `extends_any`.

Body-only edits still select nothing: neither fix reads another script's
function bodies.

### 3.2 What option 3 would have needed

An edge onto an override depends on the set of overrides, which lives in the
subclass's script. Adding `func cell_at` to a new `TriGrid extends
GridTopology` would have to re-extract every caller of
`GridTopology.cell_at`, which mention `GridTopology`, not `TriGrid`. The
closure would need "a changed script selects the mentioners of every
ancestor's name": on lovecraft-td, any edit to a grid subclass would select
every script that names `GridTopology` (34 files import it by name, the
results doc). Options 1 and 2 need nothing: `overrides` and a query-time
merge read `SUPERTYPE_OF` at query time.

## 4. Expected recall

Per class, under the three ways of scoring (same 10 methods):

| class | sites | old harness, after the fix | fixed harness, per-declaration | fixed harness, override hop counted (Q1 option 1) |
|---|---:|---|---|---|
| A string literal | 3 | missed | out of truth | out of truth |
| B operator quirk | 2 | found | found | found |
| C array subscript | 1 | found | found | found |
| D `HexGrid.new().neighbours` | 1 | missed | out (other class) | out (other class) |
| E base-typed, override sampled | 18 | missed | out (other class) | found through `overrides` (already today) |

Totals:

| scoring | today | after the fix |
|---|---|---|
| old harness unchanged | 215/240 = 89.6 % | **218/240 = 90.8 %** |
| fixed harness, per-declaration (A, D, E out; +13 `GridTopology`-typed `neighbours` sites in) | 228/231 = 98.7 % | **231/231 = 100 %** |
| fixed harness, hop counted (A, D out; E in; also the 6 + 2 `GridTopology`-typed `cell_at`/`distance` sites the old harness excluded) | 254/257 = 98.8 % | **257/257 = 100 %** |

All numbers in the two "fixed" rows except "after the fix" for B and C were
checked against the run-1 index (every base-typed site has its edge). The one
`GridFactory.make(...)`-typed site (defect 3) is left out of both rows; S5
counts it. Precision stays 100 %: both fixes draw an edge only where the
receiver's project type is proven, and the operator expression itself is
typed `Other`, not as its tail.

Beyond the sample, the quirk affects every `<operator> a.b.f(` shape (~185
lines in lovecraft-td by grep, not all project-typed). S5 also reports the
plugin's call census (`CallCensus`: resolved / untyped / engine) on the
whole project before and after, so the gain outside the 10 methods is a
number, not a guess.

## 5. Edit map

Change (all in `plugins/gdscript/src/`):

| site | lines | change |
|---|---|---|
| `extractor/bodies.rs` `Bodies::chain` | 395-441 | head: `binary_operator` (not `as`) / `unary_operator` -> type the rightmost operand, result `Other` (2.2); segment `attribute_subscript` -> member reference + element type (2.3) |
| `extractor/bodies.rs` `Bodies::type_of` | 504-550 | new `subscript` arm (element of the value's type) |
| `extractor/bodies.rs` `Bodies::visit`, `for_statement` arm | 248-269 | use the element helper instead of the inline match |
| `extractor/types.rs` `impl Typed` | 87-94 | add `element(&self) -> Typed` (`Array(T)` -> `Class(T)`, `Unknown` stays `Unknown`, rest `Other`) |
| `syntax.rs` | near `is_mention` 73-88 | add `lifted_operand(node) -> Option<Node>`: the rightmost operand of a non-`as` binary or a unary operator, descending nested ones |

Read for context, do not change: `extractor/bodies.rs` `method_call`
443-502, `member_edge` 552-577, `unknown_or_other` 604-611, `call` 335-370;
`extractor/types.rs` `member_type`/`return_type`/`resolve` 225-276,
`member_of_at` 327-339; `project/classes.rs` `Member`/`ClassFacts` 56-75,
`value_type` 223-265; `project/mod.rs` `source_changed`/`dependents`
294-364; `classes.rs::binary_operator` 267-271 (how `as` is told apart).
Tests: `extractor/tests/calls.rs` (helpers `fixture`, `tower_calls`, 67-84;
`a_walrus_variable_takes_the_declared_return_type` 167),
`project/tests.rs` (`chain_project` 146,
`a_file_reaching_a_class_only_through_a_member_chain_is_selected` 232).

## 6. Slicing

| slice | kind | model | content |
|---|---|---|---|
| S2 | implement | sonnet (rules and edit map are exact) | the edit map, `cargo fmt`, `clippy -p g-mesh-plugin-gdscript`, the touched unit tests only |
| S3 | tests | sonnet | the behaviours below in `extractor/tests/calls.rs` and `project/tests.rs`; optional: two lines in the conformance fixture (`conformance/project/game`, `expect.toml`) for B and C |
| S4 | verify | opus | `scripts/test-local.sh --base release-4.44.0`, the controls in one throwaway worktree, one background script |
| S5 | measure | sonnet | re-run GM-755's lovecraft-td query set on the branch build; fixed `analyze.py` copy (1.1), scored the way Q2 decides; census before/after; each remaining miss classed; results doc `docs/results/GM-793-lovecraft-td.md` |

Behaviours to pin, one control each (revert the code, never the test):

1. `a or x.m.f()` (binary head, member then call) draws `CALLS` onto `f`'s
   class. Control: drop the head re-association in `chain`.
2. `not x.m.f()` (unary head) does the same. Control: re-associate binary
   heads only.
3. `a or x.f(c).g()`: the lifted `g` is typed by `f`'s return type, and `f`'s
   own edge is drawn once (edge count). Control: descend only when the
   rightmost operand is an attribute without calls.
4. `var ok := a == x.m.f()` then `ok.g()`: no edge onto a project `g` that
   `f`'s return class declares (precision). Control: return the chain's
   tail type instead of `Other`.
5. `var t := d.items[i]; t.f()` with `items: Array[T]` in another file draws
   `CALLS T.f` and `REFERENCES` the member `items`. Control: revert the
   `attribute_subscript` arm.
6. `xs[i].f()` with a local `xs: Array[T]` draws `CALLS T.f`; a
   `Dictionary` subscript stays an untyped call counted by name. Control:
   revert the `subscript` arm of `type_of`.
7. Re-selection: changing `var items: Array[A]` to `Array[B]` in script X
   selects script Z that reaches it only as `y.x_ref.items[i].f()` through a
   script Y. Control: stop `dependents` after its first round (no
   transitive step).

7 controls. Unchanged behaviour (class E edges onto the base, `overrides`
on the override's page) is covered by existing tests and GM-502's; no new
control.

## 7. Owner questions

### Q1. Should a call through a base-class variable count as a caller of the subclass's version?

*The situation.* In lovecraft-td, `GridTopology` is the general grid class;
`HexGrid` and `SquareGrid` are the two real grids and each writes its own
`cell_at`. Game code holds the grid in a variable declared as the general
type, `view.grid: GridTopology`, and calls `view.grid.cell_at(p)`. Which
`cell_at` runs is known only while the game runs. Today g-mesh lists such a
call under `GridTopology.cell_at`, and when you ask for the callers of
`HexGrid.cell_at` it answers its 3 direct callers plus a note: "this
method overrides `GridTopology.cell_at`; calls through that type are listed
there". That is how g-mesh works for all five languages. GM-755's sample
counted those 18 calls as misses.

- **Keep the note, count it as found (Recommended).** Nothing changes in
  g-mesh; the measurement counts a call as found when the page's note
  points to where it is. Benefit: same behaviour in every language, no false
  rows. Risk: the user (or an agent) needs a second question to see the 26
  calls on `GridTopology.cell_at`.
- **Add an option to `find_callers` that folds those calls in.** Asking for
  `HexGrid.cell_at` with the option on returns 3 + 26 rows in one answer.
  Benefit: one call answers "who can reach this". Risk: some rows never reach
  it (a call holding a `SquareGrid` is listed too); it is a core change for
  all languages, so a separate task and release, not this one.
- **Only for GDScript, record those calls as callers of every subclass
  version.** Benefit: one call, no option. Risk: GDScript answers differently
  from the other languages, the graph grows (every base call times every
  subclass), and editing any grid subclass would make g-mesh re-read every
  file that uses `GridTopology` (34 files here).

### Q2. How should the re-measurement be scored?

*The situation.* The task's bar is "recall above 89.6 %", measured by a
script that has known errors: it counts code inside text strings as calls,
it does not see methods marked `@abstract` (so it left out 13 real calls),
and it cannot tell which class a chained call goes to. With the script
unchanged, the fix moves recall from 89.6 % to 90.8 % (218 of 240), and the
22 remaining "misses" are mostly not misses.

- **Fix the script, report both numbers (Recommended).** The corrected
  script scores today's build and the new build the same way (98.7 % ->
  100 % per method, or 98.8 % -> 100 % counting the note of Q1), and the old
  script's 90.8 % is shown next to it. Benefit: the number means what it
  says, and old and new are compared fairly. Risk: the headline number is
  not directly comparable with GM-755's published 89.6 % without reading the
  table.
- **Keep the script as it is.** Benefit: the same yardstick as GM-755.
  Risk: passes the bar by 1.2 points, and 22 of 22 remaining "misses" stay
  on the books though g-mesh answers them correctly.
