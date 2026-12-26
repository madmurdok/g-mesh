# GM-518: native TypeScript 7 server against vtsls (S17 measure)

## Verdict

- **Speed**: the native arm (B) runs the whole-project semantic pass 11x (robocora-fe) and 3.6x (excalidraw) faster than vtsls (A), and answers the first question in about 0.3 s instead of 7-9 s.
- **Edge parity**: the semantic CALLS/REFERENCES edge sets match on both repos at the (caller, kind, target) level: 212/212 on robocora-fe, 2160 shared of 2165 (A) / 2162 (B) on excalidraw in S17; 2160 of 2160 on both arms in S27 (below).
- **Overloads (S17, superseded by S27)**: S17's edge diff showed B 216 of 217 bound, 214 same ordinal as A. It undercounted: B was wrong on 25 of 36 `addEventListener` calls (trailing comma, design §11).
- **Overloads after the trailing-comma fix (S27, tip 77973189, per call site)**: of 1192 call sites into an overload set on excalidraw, B is correct on 1189, wrong on 0 and unbound on 3 (calls whose checker resolution is an implementation signature, which the bridge never binds); A is correct on 1190, wrong on 0, unbound on 2. The stored edges are identical between the arms: 219 of 220 overload edges bound, same ordinal on all 219. Target B >= A is met up to one site (3 against 2 unbound).
- Speed is unchanged by the fix: semantic pass 8.3 s (B) against 41.8 s (A) on excalidraw in S27.
- Decision for the owner: none open on correctness. The 3 B-unbound sites are listed below; closing them needs the bridge to accept a signature list shorter than the declaration list, which is not worth it.

## Method

- Binary: `target/release/g-mesh` of branch `feat/GM-518-tsgo-typescript-semantic-tier` (tip 41d06aec), built once.
- Repos: `robocora-fe` @ `d7b638974fa1` (317 ts files, node_modules present), used in place. `git status` was empty before and after every arm.
- excalidraw: `g-mesh-bench/corpora/excalidraw` holds only task fixtures and no source, and the registry path does not exist on this machine. excalidraw @ `1acf66edabc2ac5bbd4aed0714aed7dca7cc2aab` (the registry's revision) was cloned to `.data/g-mesh/gm518/excalidraw` and `yarn install --frozen-lockfile --ignore-scripts` run there (658 indexed ts files).
- Forcing the arm: `G_MESH_SERVERS_DIR` points at a per-arm copy of `g-mesh servers install typescript`'s output (the managed layout of ADR 0049). Arm A holds only `vtsls/0.3.0` and `node/22.24.0`, so the plugin picks the managed vtsls (`semantic tier: ... node (0.3.0, found on the managed servers directory)`). Arm B holds only `tsgo/7.1.2` (`typescript@7.1.2` `lib/tsc`), so the plugin picks `Version 7.1.2` and the signatureHelp path. No `tsc`/`tsgo` on `PATH`. The log line of every run confirmed the engine.
- Fresh index per arm and repo: `HOME` is a new directory per (repo, arm), so the index is `<home>/.g-mesh/projects/<hash>`. No embedding model is installed there, so embeddings are skipped. Each arm ran `g-mesh reindex` 3 times (it wipes, walks and runs the semantic pass in-process). Exit code 2 on every run only means the python and rust plugin binaries are not built in this worktree; the typescript pass completed.
- Semantic pass time: the plugin's own `semantic pass: ... in Ns` line. Reindex `real/user/sys` from `/usr/bin/time -p` includes the walk of every plugin.
- Time to first semantic answer: a Node LSP client (the GM-518 §6 method) starts the same server command, sends the plugin's settings, opens one file and asks `definition` every 200 ms until non-empty. robocora-fe: `toDecimal(` in `DataSources.tsx` (answer `decimal.ts:32:17`); excalidraw: `isInvisiblySmallElement(` in `actions/actionFinalize.tsx` (answer `sizeHelpers.ts:30:14`). The answers were the same on every run and both arms.
- Edge diff: the three indexes' `index.db` were copied after run 3 and compared by `/private/tmp/.../s17/analyze.py` on semantic, resolved CALLS/REFERENCES edges. Key: caller file, line, qualified name, kind, target file, line, name, `toDeclaration`. An overload site is an edge to a node with more than one declaration, at least one bodiless. The edge table has no call-site line, so file:line below is the start of the calling symbol.

## Machine

darwin x86_64, Node 22.23.4 (PATH) and 22.24.0 (managed, arm A), the machine was shared and busy. Load averages (1 min) read before each run are in the tables. The arms ran one after the other (rob A, rob B, exc A, exc B), so load is not equal between arms.

## Semantic pass and reindex (3 runs each)

| Repo | Arm | load 1m | semantic pass (s) | reindex real (s) | user (s) | sys (s) |
|---|---|---|---|---|---|---|
| robocora-fe | A vtsls | 12.6 / 10.2 / 8.4 | 27.3 / 25.6 / 34.5 | 31.2 / 30.7 / 40.2 | 9.6 / 10.0 / 11.0 | 1.8 / 1.8 / 2.0 |
| robocora-fe | B tsc 7.1.2 | 9.3 / 10.2 / 10.0 | 2.48 / 2.37 / 2.37 | 8.5 / 6.2 / 6.1 | 13.5 / 11.9 / 11.5 | 2.5 / 2.1 / 2.0 |
| excalidraw | A vtsls | 9.6 / 6.3 / 4.7 | 73.0 / 65.2 / 110.0 | 97.8 / 87.4 / 141.1 | 32.5 / 27.4 / 45.6 | 5.5 / 4.3 / 7.3 |
| excalidraw | B tsc 7.1.2 | 12.7 / 14.1 / 10.8 | 18.2 / 18.6 / 20.0 | 50.1 / 51.6 / 58.6 | 73.0 / 74.3 / 79.9 | 10.7 / 10.8 / 11.9 |

Reading the clocks: arm A has real much larger than user (31 s against 10 s; 98 s against 33 s). The vtsls process spends the time waiting on its own tsserver child (its CPU is partly outside `time`'s figures) and on its answers, since the bridge asks question by question. Arm B has user above real: the native server loads the project on several threads, so it is CPU-bound, and the walk and the other plugins take the rest of B's reindex time (50 s reindex against 18 s pass on excalidraw).

## Time to first semantic answer (3 runs each)

| Repo | Arm | load 1m | initialize (ms) | first correct answer (ms) | real / user / sys (s) |
|---|---|---|---|---|---|
| robocora-fe | A vtsls | 8.5 / 8.1 / 7.7 | 265 / 232 / 284 | 6766 / 6507 / 7054 | 7.46 / 7.16 / 7.76; user 0.4, sys 0.1 |
| robocora-fe | B tsc 7 | 9.5 / 9.6 / 9.6 | 21 / 18 / 23 | 278 / 333 / 297 | 0.70 / 0.75 / 0.72; user 1.3-1.5, sys 0.4 |
| excalidraw | A vtsls | 13.1 / 12.1 / 12.1 | 345 / 414 / 414 | 8529 / 9020 / 8371 | 9.33 / 9.93 / 9.28; user 0.5-0.6, sys 0.1 |
| excalidraw | B tsc 7 | 18.1 / 18.1 / 18.3 | 25 / 28 / 70 | 363 / 340 / 569 | 0.82 / 0.83 / 1.21; user 1.3-1.4, sys 0.4 |

Arm A real is 7-9 s at user 0.4-0.6 s: the client waits for vtsls's tsserver child to load the project (its CPU is not in the client's `time`). B is CPU-bound (user above real).

## Edge-set diff

Semantic, resolved CALLS and REFERENCES edges, from run 3's index of each arm.

| Repo | A | B | only A | only B | both |
|---|---|---|---|---|---|
| robocora-fe | 212 (CALLS 192, REFERENCES 20) | 212 (192, 20) | 0 | 0 | 212 |
| excalidraw | 2165 (CALLS 1917+, REFERENCES 243) | 2162 | 5 | 2 | 2160 |

On excalidraw, ignoring the overload ordinal (caller, kind, target) the sets are identical: 0 only-A, 0 only-B. All 7 differing rows are overload ordinals.

| Overload-target CALLS edges | robocora-fe | excalidraw A | excalidraw B |
|---|---|---|---|
| edges | 0 | 220 | 217 |
| bound (`toDeclaration` set) | 0 | 219 | 216 |
| bound, same ordinal in both | - | 214 | 214 |
| bound, different ordinal | - | 3 | 3 |
| bound only in A (B has no edge) | - | 3 | - |

False-empty (A bound, B left no edge): 3 edges, all `App#addEventListeners` (`packages/excalidraw/components/App.tsx:3837`) to `addEventListener` (`packages/common/src/utils.ts`) ordinals 3, 4, 5; B binds only ordinals 0 and 2 for that caller. The overloads are: 0 window+K, 1 window+string, 2 document+K, 3 document+string, 4 FontFaceSet+K, 5 HTMLElement+K. The caller has `addEventListener(document.fonts, "loadingdone", ...)` (4) and calls with `HTMLElement | null` (5) that B did not bind. Nothing here is a false-empty on robocora-fe.

False-bound (different ordinal) samples, all A against B:

1. `packages/excalidraw/components/LibraryMenu.tsx:263 LibraryMenu` to `addEventListener(document, EVENT.KEYDOWN, (event) => ...)`: A ordinal 2 (document+K, matches the argument types), B ordinal 0 (window+K, does not). The last argument is an untyped lambda.
2. `packages/excalidraw/components/App.tsx:1515 App#handleIframeLikeCenterClick` to `pointFrom(viewportCoordsToSceneCoords(...))`, a one-argument call: A ordinal 1, B ordinal 0 (the `(x, y)` overload, which needs two arguments).
3. Same caller as the false-empty above: A binds ordinal 3 where B has none (counted there).

Samples requested "5-10 each way": the sets differ in only 5 (A) and 2 (B) rows, all listed above, so there is nothing more to sample.

## Notes for the risk table (§8)

- `window/logMessage` volume: no visible effect on the native pass time (2.4 s and 18-20 s).
- Not measured here: the other platforms and the Alpine container of the S7 row, and unbuilt python/rust plugins (their failure to index is not related).
- Raw data (logs, db copies, scripts): `/private/tmp/claude-501/s/616492772911/scratchpad/s17/out` (not durable).

## S27: per-call overload binding after the trailing-comma fix

Measured on excalidraw @1acf66ed, branch tip 77973189, `target/release/g-mesh` and `g-mesh-plugin-typescript` both rebuilt at the tip (the plugin is a separate binary: a first run with the stale plugin from before the fix reproduced S17, B binding `LibraryMenu` to ordinal 0 and `App#addEventListeners` to {0, 2} only, so it serves as the control; after rebuilding, B binds {0, 2, 3, 4, 5} like A). One fresh-`HOME` reindex per arm, arms forced as in S17. Excalidraw's tree was clean before and after. robocora-fe has no overload call sites and was skipped.

### How per-site bindings were obtained

The index keeps one edge per (caller, target, ordinal) and no call-site line, so the stored binding cannot be read per site. Instead:

- **Sites**: every `CallExpression` in the project's TypeScript program (excalidraw's own typescript 5.9.3, root tsconfig, 658 indexed files) whose checker-resolved signature (`getResolvedSignature`) is a declaration of a node that the index stores as an overload set (more than one declaration, at least one bodiless). 1192 sites in 97 files; 199 end in a trailing comma. By target: `pointFrom` 1119, `addEventListener` 36, `toBrandedType` 14, `useAppStateValue` 5, `dataView` 4, `useOnAppStateChange` 3, `AppEventBus#on` 11.
- **Reference**: the checker's own resolution, mapped to the index's declaration ordinal. It is the upstream-equivalent resolution (the one `definition` and `hover` use, not signature help). It agrees with S18's result on the 36 `addEventListener`-class calls it covers (A and B both match it on all of them).
- **Arm B**: a replica of the bridge's question per site, run against the managed native server: the file's trailing commas of these sites are blanked in the opened text, `signatureHelp` just inside the call's `(`, `activeSignature` indexes the target's bodiless ordinals; unbound when the call's arguments are unreadable, the comma could not be blanked, or the signature count differs from the candidate count (the bridge's rules in `ask_signature` / `signature_helped`).
- **Arm A**: `definition` at the callee on the unmodified text, mapped to an ordinal; unbound when it does not land in exactly one declaration of the set.
- **Check that the replica is what g-mesh stored**: every (caller file, target, ordinal) in the stored B index that the sites touch is in the replica's result (0 stored-not-replica), and the stored overload edges are identical between the arms (below). 367 sites are in files where the index holds no edge to the target at all, in either arm (343 of them in `tests/` and `__tests__` files, 24 elsewhere, e.g. `Scene.ts` `toBrandedType`): the index never asked about them, so they have no stored binding; they are counted in the per-site totals but say nothing about the stored index.

### Per-call result (1192 sites)

| | B correct | B wrong (target 0) | B unbound | A correct | A wrong | A unbound |
|---|---|---|---|---|---|---|
| all sites | 1189 | 0 | 3 | 1190 | 0 | 2 |
| sites the index has an edge for (824) | 822 | 0 | 2 | 822 | 0 | 2 |
| sites ending in a trailing comma with reference ordinal other than 0 (27) | 26 | 0 | 1 | - | - | - |

B wrong sites: none. For comparison S18 found B wrong on 25 of 36 calls before the fix.

B unbound (3), reason `signatureHelp` lists 1 signature and the set has 3 or 2 candidates, so the bridge leaves them unbound; the checker resolves these calls to the implementation signature of the set (declaration with a body), which A binds as ordinal 3 / 2:

- `packages/excalidraw/hooks/useAppStateValue.ts:158` and `:166`, `useOnAppStateChange` (3 candidates)
- `packages/common/src/appEventBus.ts:73`, `AppEventBus#on` (2 candidates)

None is unbound because of a comma (comma not blanked: 0; unreadable arguments: 0).

A unbound (2): `packages/excalidraw/data/encode.ts:261` and `:276`, `dataView`: `definition` returns one location outside the set's declarations (the reference ordinal is 0).

### Stored edges and S17 comparison

| Overload-target CALLS edges (S27, one run each) | excalidraw A | excalidraw B | S17 A | S17 B |
|---|---|---|---|---|
| edges | 220 | 220 | 220 | 217 |
| bound (`toDeclaration` set) | 219 | 219 | 219 | 216 |
| bound, same ordinal in both | 219 | 219 | 214 | 214 |
| bound, different ordinal | 0 | 0 | 3 | 3 |
| only A / only B | 0 / 0 | 0 / 0 | 3 / 0 | 3 / 0 |

Semantic CALLS/REFERENCES edge diff: A 2160, B 2160 unique rows, only-A 0, only-B 0, both 2160 (CALLS 1917, REFERENCES 243 each); S17 had 5 only-A and 2 only-B.

### Semantic pass time (one run per arm)

`uptime` before each reindex: load averages (1 / 5 / 15 min) 4.36 / 3.66 / 3.59 for A and 4.34 / 3.75 / 3.63 for B, against 5-14 in S17.

| Arm | semantic pass (s) | reindex real (s) | user (s) | sys (s) |
|---|---|---|---|---|
| A vtsls 0.3.0 | 41.8 | 57.7 | 20.2 | 3.1 |
| B tsc 7.1.2 | 8.3 | 24.2 | 41.8 | 6.2 |

B user above real (CPU-bound, multi-threaded); A real far above user (waiting on its tsserver child). The pass is 5.0x faster on B in this run (3.6x in S17 under heavier load); the fix adds the comma-blanking of the server's copy and does not slow it visibly (S17 B: 18-20 s at load 11-14, so not comparable). One run per arm: no spread is known.

Raw data: `/private/tmp/claude-501/s/616492772911/scratchpad/s27` (`out/` is the run after the plugin rebuild, `out-stale-plugin/` the control; not durable).
