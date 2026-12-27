# GM-794 measure: Godot scenes on lovecraft-td

Design: `docs/design/GM-755-gdscript-plugin.md` 9.8 (S6 row). After = `1d94cf5e`
(feat/GM-794-gdscript-tscn-scenes); base = `31c34ff3` (`cc0eba03^1`, release-4.44.0
before GM-794). Corpus: `lovecraft-td` copied per run (original untouched): 19
`.tscn` (16 in `addons/gdUnit4`, 3 project scenes with no connections), 45
`[connection]`, 23 script attachments, 12 instances. Harness (outside git):
`.data/g-mesh/GM-794/tools/` (`items.py`, `live.py`, `report.py`), queries over
`g-mesh mcp-shim`, each handler anchored by `symbol_id` from the target script's
outline (bare name only when the handler is not declared in the attached script).
Target script of a connection is resolved by the harness's own scene parse
(own script, else instanced scene's root script).

## 1. Connections (45)

| Result | Count |
|---|---|
| `find_references(handler)` lists the scene | 44 |
| Stale handler (`_on_status_bar_tree_view_mode_changed` in `GdUnitInspector.tscn`, declared nowhere): no declaration, no row | 1 |
| Rows for a method that is not that connection's handler | 0 |

Precision, from the index (every `REFERENCES` edge whose source is a `.tscn`
and whose target is a function): 32 rows, all 32 match a `(scene, method)` of a
connection in that scene and point into the script attached to the target node.
44 connections collapse to 32 distinct `(scene, method)` pairs (one scene
connects `_on_select_*_item_by_state` five times). Precision 100%; recall 44/44
non-stale. Misses by reason: stale handler 1 (expected).
After the paging fix all 45 queries are anchored by symbol id in the attached script (no bare-name queries).

Harness note: the first pass counted 43 and queried 12 handlers by bare name because `get_file_outline` returned one page of a long script (`_on_tree_item_mouse_selected` is at line 1161); the index already had the edges. The outline is now paged and the pass rerun.

## 2. Signals declared by a project script (Q8)

11 connections (all from `StatusBar`, `select_*_next/prevous`,
`tree_view_mode_changed`) name a signal declared by a project script:
11/11 `find_references(signal)` list the scene (edge kind `REFERENCES`, 11
Variable-kind rows in the index).

## 3. Attachments (23)

`find_references(script class)` lists its scene: 23/23.
`get_dependencies(Incoming)` of the attached script lists its scene: 23/23.
12 scripts are scene-only (Incoming = just the scene), all 12 found (task asked
for 3).

## 4. Instances (12)

`get_dependencies(Outgoing)` of the instancing scene lists the instanced scene:
12/12. Scene-sourced edges in total: 35 IMPORTS (12 instances + 23 attachments),
23 REFERENCES to types, 32 REFERENCES to functions, 11 REFERENCES to signals.

## 5. Live edit (daemon, own `G_MESH_HOME`, copy of the project)

On `addons/gdUnit4/src/update/GdUnitUpdate.tscn`/`.gd` (`GdUnitUpdate`):

| Step | Result |
|---|---|
| baseline | `_on_update_pressed` lists the scene |
| rename the handler in the `.tscn` only | old name stops listing the scene after 6.0 s; new name has no declaration |
| rename the function in the `.gd` too | new name lists the scene after 1.7 s |
| script renamed back | scene row gone (0.1 s) |
| scene renamed back | scene listed again (1.0 s) |
| truncated copy of `GdUnitInspector.tscn` (cut inside the first `[connection`), added live | no failure; daemon log: `Truncated.tscn:58: a section header without its closing ']'; kept the records before it`; outline/deps answer, sibling queries unaffected |
| cold index with the truncated scene present | exit 0, same log line |

## 6. Cold index time

Time to index-ready = a fresh `G_MESH_HOME` and a fresh copy, `/usr/bin/time -p`
around a client that makes one blocking call (returns when the index is ready).
Three runs per arm, interleaved, after `uptime` load < 4; no leftover daemons
(0 checked at the end).

| Arm | real (s) | daemon group CPU (s) | nodes | edges |
|---|---|---|---|---|
| base | 22.25, 21.45, 21.04 | 13.71, 13.16, 12.88 | 43248 | 127394 |
| after | 21.20, 21.57, 20.79 | 13.26, 13.65, 12.90 | 43333 | 127500 |

Client `user` 0.14 s, `sys` 0.04 s in every run (the work is in the daemon:
CPU from `ps` of its process group). Difference is within run-to-run noise.
Graph delta: +85 nodes (19 scene File nodes, 66 Module nodes), +106 edges (101 sourced at scene nodes: 35 IMPORTS, 66 REFERENCES; the other 5 not attributed).

Not valid, kept out of the table: a first pass timed `g-mesh deps --json`, which
returns before the index is complete (22 s with 69329 edges in one run), and ran
while five earlier daemons of mine were still alive (load 50-300); `summary_firstpass_loaded.txt`
in the data dir. Cause: `g-mesh stop` run from the wrong cwd.
