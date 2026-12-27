# GM-793/S10: lovecraft-td `find_callers` sample, before and after

Re-run of GM-755/S22's sample (`docs/results/GM-755-lovecraft-td.md`: 10 methods) on two release builds of the same
checkout, same lovecraft-td source (APFS clone per run), same pipeline as GM-755's `tools/all.sh`:

- **today**: `4eb2cf48` (release-4.44.0 before GM-793), detached throwaway worktree `GM-793-base`, removed afterwards.
  Its gdscript plugin and core are identical to GM-755's measured build (`git diff 523b2eae 4eb2cf48` over
  `plugins/gdscript core core-mcp` is version bumps only), so GM-755's published 215/240 is reproduced, not reused.
- **after**: branch tip `24d326e3` (`feat/GM-793-gdscript-member-chains`).

Raw data, scripts, answers: `/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-793/e2e/`
(`tools/all.sh`, `tools/analyze.py` = GM-755's, unchanged; `tools/analyze_fixed.py`; `tools/census.rs`;
`summary.txt`; `<arm>/out.jsonl`, `old.txt`, `perdecl.txt`, `hop.txt`, `miss_*.jsonl`, `old_allmiss.txt`).

## Scoring

Three rows, as decided by the owner ("Исправить скрипт, показать оба", design section 4):

1. **old harness**: `analyze.py` unchanged.
2. **fixed, per-declaration**: `analyze_fixed.py perdecl`. A site counts for the declaration its receiver type resolves to.
3. **fixed, override hop counted**: `analyze_fixed.py hop`. Also counts a site typed by an ancestor that the sampled class
   overrides; it is found when the enclosing function is a caller of the ancestor member on its own page **and** the
   sampled method's page names that ancestor in `overrides` (so a query for `GridTopology.cell_at` / `.distance` is added).

`analyze_fixed.py` fixes the four defects of design 1.1: `@abstract func` is a declaration; string literals and comments
are blanked (triple-quoted too); `var g := C.f()` is typed by `f`'s `->` type (`C.new()` by `C`); chain receivers are
typed through field types, method return types, constructors, `:=` locals from chains and `preload` aliases. A receiver
it cannot type stays in the truth set (conservative against g-mesh). Precision = rows whose function contains a call
site of that name (as in GM-755).

## Results

| scoring | today | after | design's expectation |
|---|---|---|---|
| old harness | 215/240 = 89.6 % | **218/240 = 90.8 %** | 218/240 |
| fixed, per-declaration | 225/228 = 98.7 % | **228/228 = 100 %** | 228/231 -> 231/231 |
| fixed, override hop counted | 251/254 = 98.8 % | **254/254 = 100 %** | 254/257 -> 257/257 |
| precision (all three) | 186/186 = 100 % | **189/189 = 100 %** | 100 % |

Acceptance: recall 90.8 % > 89.6 % on the old harness, precision 100 %. Met.

The fixed rows' truth sets are 3 smaller than the design's (228 vs 231, 254 vs 257): the design counted the
`GridFactory.make(...).neighbours` site and the like by hand; the same three sites are "found" in both arms here and the
deltas (+3 found) are identical to the design's. Function-level recall (old harness): 87.3 % -> 88.8 %.

Per method (fixed per-declaration, found/truth, today -> after): `GridTopology.neighbours` 46/48 -> 48/48,
`EnemyTrait.on_tick` 0/1 -> 1/1, all other eight methods unchanged and complete. With the hop: `HexGrid.cell_at` 26/26
and `SquareGrid.distance` 9/9 in both arms (the hop is already served today by GM-502's `overrides`).

Rows returned by `neighbours` 42 -> 44, `on_tick` 0 -> 1; no wrong row added.

## Call census (plugin `CallCensus`, whole project, 652 files)

`tools/census.rs` (an untracked `examples/` file in each worktree, not committed) loads the project like the plugin and
sums `extract_with_census` over every `.gd` file.

| | resolved | untyped | engine | total |
|---|---:|---:|---:|---:|
| today (`4eb2cf48`) | 65,814 | 4,326 | 21,210 | 91,350 |
| after (`24d326e3`) | 65,958 | 3,921 | 21,471 | 91,350 |
| delta | +144 | -405 | +261 | 0 |

`CALLS` edges in the index: 43,347 -> 43,460 (+113; the census counts call sites, the index merges duplicates per
caller/target); `REFERENCES` 44,577 -> 46,646 (+2,069: operator-lifted and subscripted members are now referenced).
Of the 405 sites leaving "untyped", 144 became project calls and 261 became engine calls (the receiver now types as a
built-in such as `Array`/`Dictionary`/`Vector2i`, so no project target exists).

## Remaining misses, by class

Fixed rows after: **none**.

Old harness after (22, all harness artefacts or by-design, none a plugin miss; list in `old_allmiss.txt`):

| class | sites | reason |
|---|---:|---|
| A. string literal | 3 | `tests/architecture_guard_test.gd` code samples inside strings (old harness scans strings as code) |
| D. constructor receiver | 1 | `tests/barricade_variants_test.gd:106` `HexGrid.new(..).neighbours`: statically `HexGrid.neighbours`, not the base |
| E. base-typed receiver, override sampled | 18 | `grid: GridTopology` calls of `cell_at`/`distance`; edges exist on `GridTopology.*`, `overrides` on the override's page names it (row 3 counts them found) |

Today (fixed rows, 3): `tests/map_sheet_test.gd:145` and `tests/map_edit_test.gd:324` (operator-lifted chain, class B) and
`sim/core/systems/trait_system.gd:53` (typed-array subscript, class C); all three are found after.

## Surprises and caveats

- The harness's `wrong-class rows` check (a returned function whose only same-name sites are typed to another class) reports 3 rows in
  both arms (`tests/lighthouse_goal_set_test.gd`, `f.cost_at` / `f.next_hop`): the harness types `f` as `String` from
  another declaration of `f` in that file (whole-file name scan), the plugin's answer there is not shown to be wrong.
  Not counted against precision, which uses GM-755's rule.
- Engine-call share grew more than the resolved share (+261 vs +144): most newly typed receivers are built-ins.

## Machine state

Intel Mac, rustup cargo 1.100.1 (`~/.cargo/bin`), release builds. The machine was heavily loaded by other work at the
start (`uptime`: load averages 7.90 30.03 74.76 at 15:53; earlier dry runs saw 22/35/56 and 30/83/155); each index run
waited for load < 10 (up to 900 s). Index runs are cold (`/usr/bin/time -p g-mesh deps --json`, new home and clone):

| run | real | user | sys | load at start |
|---|---:|---:|---:|---|
| after run1 | 49.63 | 0.43 | 0.26 | 9.17 32.12 60.66 |
| after run2 | 37.58 | 0.30 | 0.18 | 9.17 23.37 52.18 |
| today run1 | 31.36 | 0.37 | 0.24 | 9.04 20.85 49.43 |
| today run2 | 30.39 | 0.25 | 0.16 | 6.92 17.65 45.96 |

`user`/`sys` are the CLI client's; the daemon indexes in another process, so `real` is the wall time to a ready index
(`real` >> `user` means waiting for the daemon). After is 7-19 s slower in `real`, within the load noise of the run (the
after runs started at load 9, the today runs at 7-9 and a falling average); not a finding without a quiet-machine repeat.
Cold release build of the workspace for "after": `real 830.28 user 218.20 sys 49.14` (loaded machine); "today": seeded by
`cp -c -R` of that `target/release`, `real 197.56 user 89.53 sys 7.36`. Query times: max 0.024 s (after), 0.014 s (today), 0 errors.
