# GM-755/S22: the GDScript plugin on lovecraft-td

Measured 2026-12-26 on branch `feat/GM-755-gdscript-plugin` (tip 523b2eae), release build
(`cargo build --release --workspace`, rustup 1.100.1, 4 min 46 s cold: `real 286.06 user 151.12 sys 31.73`),
plugin version 4.43.0. Raw logs, scripts, query answers:
`/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-755/e2e/` (`tools/all.sh`, `tools/q.py`, `tools/analyze.py`,
`summary.txt`, `out_lt.jsonl`, `analysis2.txt`, `run1/`, `run2/`).

## Method

- Project: lovecraft-td, 652 `.gd` files (416 project scripts + 236 under `addons/gdUnit4`), no `[autoload]` section in
  `project.godot`. Read-only: each run indexes a fresh APFS clone (`cp -c -R`) under `e2e/run<N>/`, so the user's daemon
  and `~/.g-mesh` were not touched.
- Isolated daemon: `G_MESH_HOME` (a symlink with a short path, the socket path limit is 103 bytes),
  `G_MESH_PLUGIN_ROOTS_OVERRIDE=<worktree>/plugins`, `G_MESH_INDEX_WAIT_CAP_MS=0`; the plugin command resolves to the
  worktree's `target/release/g-mesh-plugin-gdscript`.
- Cold index: `/usr/bin/time -p g-mesh deps --json` in the clone (starts a daemon on an empty home and waits for the
  structural index), twice, each on a new home and a new clone.
- Queries: MCP over stdio to `g-mesh mcp-shim` (`tools/q.py`), after the first index. The tool names used are the
  server's own (`get_file_outline`, `find_definition`, `find_callers`, `find_references`, `get_dependencies`).
- Dry run of the whole query part on `plugins/gdscript/conformance/project/game` first (fixed two harness bugs there).
- g-mesh calls used to find how to run an isolated server: `search_code("PLUGIN_ROOTS_OVERRIDE")` on the main checkout's
  index (found `plugin_manifest::roots_with_override`, `knobs::PLUGIN_ROOTS_OVERRIDE`).

## Machine state

Intel i7-1068NG7 (8 logical CPUs), other sessions active (load 8-9).

| run | start | `time -p` real | user / sys (the `deps` client only; the daemon is not its child) | load at start / end (1 / 5 / 15 min) |
|---|---|---:|---|---|
| 1 | 23:29 | 33.23 s | 0.23 / 0.15 | 9.02 23.89 24.79 / 8.52 22.09 24.10 |
| 2 | 23:30 | 37.65 s | 0.36 / 0.20 | 8.21 20.72 23.53 / 9.00 19.51 22.97 |

`user` near 0 is expected: the client waits on the daemon. The 1-minute load was 8-9, above the usual gate (below 10 is
the repo's rule, so the gate held); both runs are under load and the 4 s spread is within that.

## Index: time and counts

- Cold, whole project (walk of all five languages, structural index; 8 Python files in the project are included):
  **33.2 s and 37.7 s**. The daemon log carries no per-plugin timestamps (8 lines, only
  `[gdscript] bulk index complete: 652 file(s), 45845 node(s), 123754 edge(s)`), so the gdscript plugin's own share is
  not measured. The progress line shows the walk was in gdscript for most of the wait (`walking gdscript ... 66,001 /
  122,001 / 166,001 nodes and edges` at the three 3-second polls of run 2) and reached `typescript, 5/5` only at the end.
- Counts, gdscript language (index DB after run 1):

| node kind | count | | edge kind (source, all languages) | count |
|---|---:|---|---|---:|
| File | 652 | | CALLS (syntactic) | 43,347 |
| Function | 10,144 | | REFERENCES | 44,577 |
| Type | 778 | | DEFINES | 16,719 |
| Variable | 5,085 | | EXPORTS | 16,363 |
| Module | 25,417 | | IMPORTS (resolved / unresolved) | 3,769 / 53 |
| total | 42,076 | | SUPERTYPE_OF | 384 |

  The DB also holds the 8 Python files (417 nodes) and 50 Python semantic CALLS edges, so edge totals are for all
  languages (gdscript alone: 123,754 per the log).
- Error nodes (`hasSyntaxErrors`): **2 of 652 files**, both third-party:
  `addons/gdUnit4/src/core/GdDiffTool.gd`, `addons/gdUnit4/src/core/parse/GdScriptParser.gd`. `g-mesh status --json`
  lists the same two as `syntaxErrorFiles`.
- Unresolved IMPORTS: 53 of 3,822 (1.4 %), not examined further.

## The four criteria

All four: **pass**. Each query ran in 1-11 ms warm. Project-relative paths.

1. **Outline.** `get_file_outline {file_path: "sim/grid/hex_grid.gd"}`: 23 rows, `HexGrid` (Type, line 0), variables
   `NEIGHBOUR_OFFSETS, _w, _h, _r, _pitch, _cells`, functions `_init, kind, centre, neighbours, distance,
   radius_slack, steps, ...`. `enemy_trait.gd`: 18 rows (`EnemyTrait`, consts `ON_SPAWN..NEAR_TOWER`, `id, params,
   hooks, pending, parse_params, on_spawn, on_tick, ...`). `ui/tower_picker.gd` (has a `signal`): 60 rows, first page
   (`hasMore: true`), `hovered_changed` is listed as a Variable at line 25.
2. **Definition.** `find_definition {symbol_name: "HexGrid"}`: `class_name HexGrid extends GridTopology`,
   `sim/grid/hex_grid.gd:0`, `resolvedBy: qualifiedName`. `HexGrid.cell_at`: `func cell_at(p: Vector2) -> Vector2i`,
   `hex_grid.gd:79`. `GridTopology.neighbours`: `@abstract func neighbours(cell: Vector2i) -> Array[Vector2i]`,
   `sim/grid/grid_topology.gd:21`. Also `WalkField`, `Simulation.build_tower` (`simulation.gd:206`).
3. **Callers / references across files.** `find_callers {symbol_name: "Simulation.build_tower", limit: 2000}`: 61 caller
   functions (`hasMore: false`), 71 of 71 truth sites found (table below); `find_references` returns the same 61 rows,
   all `referenceKind: CALLS`, none unresolved. `GridTopology.neighbours`: 42 callers.
4. **Dependencies.** `get_dependencies {file_path: "sim/grid/hex_grid.gd", direction: "Outgoing", max_depth: 1}`: 1 file,
   `sim/grid/grid_topology.gd` (from `extends GridTopology`). `{file_path: "sim/grid/grid_topology.gd", direction:
   "Incoming"}`: 34 files (`sim/mapgen/gen_map.gd, sim/grid/walk_field.gd, sim/core/sim_route.gd, ...`; the
   class name is only mentioned, not imported by path), `truncated: true, truncatedBy: maxDepth` at depth 1.
   `scenes/sanity_fx.gd` Outgoing: 6 files (`sim_event.gd, board_view.gd, sim_enums.gd, whisper_audio.gd,
   sanity_config.gd, game.gd`), the `preload("res://...")` and named-class targets.

## Recall and precision of `find_callers` (10 methods)

Ground truth: every `name(` call site in the 652 files by regex (comments and `func` lines dropped), each site's receiver
classed by a small static pass (`tools/analyze.py`): `self`/implicit/`super` take the file's class (or its parent),
`Class.m()` the class, `x.m()` the declared type of `x` in the same file (`x: T`, `var x := T.f()`), `a.b.m()` a chain,
anything else untyped. A site whose receiver type resolves `m` to another class (nearest definer up the `extends` chain
is not the sampled class) is excluded ("other class"). Found/missed is judged per site by (file, enclosing function name);
the function name is used because a row's `startLine` includes the leading `##` doc comments and annotations. Precision:
returned rows that have at least one grep site for the name in that function.

| method | kind | rows | truth sites | found | missed | miss reasons | false rows | other-class sites excluded |
|---|---|---:|---:|---:|---:|---|---:|---:|
| GridTopology.neighbours | abstract base, overridden in Hex/Square | 42 | 36 | 32 | 4 | 3 member chain, 1 untyped (in a string literal) | 0 | 30 |
| HexGrid.cell_at | override | 3 | 20 | 5 | 15 | 13 member chain, 2 inferred type | 0 | 12 |
| SquareGrid.distance | override | 1 | 8 | 4 | 4 | 2 member chain, 1 inferred, 1 untyped (string literal) | 0 | 10 |
| WalkField.cost_at | instance, subclass `RouteField` | 21 | 31 | 31 | 0 | | 0 | 0 |
| WalkField.next_hop | instance | 6 | 6 | 6 | 0 | | 0 | 0 |
| WalkField.over_cells | static via class name | 15 | 17 | 17 | 0 | | 0 | 0 |
| GridFactory.make | static via class name | 25 | 31 | 30 | 1 | 1 class name inside a string literal (a test's embedded source) | 0 | 3 |
| SimClock.advance | instance, common name | 12 | 19 | 19 | 0 | | 0 | 133 |
| Simulation.build_tower | instance, most callers | 61 | 71 | 71 | 0 | | 0 | 2 |
| EnemyTrait.on_tick | virtual hook, overridden | 0 | 1 | 0 | 1 | inferred receiver (`var t := ...; t.on_tick(...)`), dispatched through a hook table | n/a | 0 |
| **total** | | 186 | 240 | 215 | 25 | | 0 | |

Site recall **215/240 = 89.6 %**; function-level recall 172/197 = 87.3 %; precision **186/186 = 100 %**. No autoload
singleton exists in lovecraft-td, so "autoload-reached" is covered by the class-name-reached static calls
(`WalkField.over_cells`, `GridFactory.make`: 47 of 48 sites found, the miss is inside a string literal).

Reading the misses:

- Member chains (`view.grid.cell_at(...)`, `m.grid.neighbours(...)`, `sim.config.map.grid.distance(...)`): the plan
  declares `receiver_calls_structural = "unresolved"`, so no edge. For `HexGrid.cell_at` and `SquareGrid.distance`
  the 13 + 2 member-chain sites mostly go through a field `grid` typed `GridTopology`, i.e. they statically resolve to the abstract base
  method; the sampled override would be reached only by dispatch, so the chain misses are an upper bound on real misses.
  `find_callers` of the base methods was not run for them.
- Inferred receivers (`var dist := WalkField.over_cells(...)`; `dist.cost_at(c)`) were found for `WalkField` (all
  sites). The 3 inferred misses are `var x := <non-constructor call>` (type unknown without a return-type pass) and the
  `on_tick` hook table.
- 3 of the 25 misses are grep matches inside string literals of `tests/architecture_guard_test.gd` (code samples as
  text); they are the harness's false sites, not g-mesh misses (so true recall is about 90.9 %, 215/237).
- Method-name collisions are handled: `SimClock.advance` excludes 133 sites of other classes' `advance` (`Game.advance`
  etc.) and returns none of them (precision 100 %).
- Receiver type untyped sites (no declaration in the same file) are counted in the truth even though some may belong to
  another class with the same method name; recall has a small optimistic-to-pessimistic bias there (2 sites in total).

## Limitations observed

- Member-chain receivers produce no CALLS edge (by design, `receiver_calls_structural = "unresolved"`).
- Declared-type resolution is per file; `var x := f()` with a non-constructor `f` stays unresolved.
- The gdscript plugin's own indexing time is not in the daemon log; the 33-38 s is the whole-project structural walk
  under load 8-9 (the project is 652 scripts, 42 k gdscript nodes).
- `.tscn` signal connections and scene-attached scripts are not parsed (owner decision: next release); a handler
  connected only in a scene shows no caller.
- 2 third-party files (gdUnit4) carry `hasSyntaxErrors`; their graph is partial.
- `find_callers` rows carry the caller function, not the call line, so site-level precision cannot be read from a row.
