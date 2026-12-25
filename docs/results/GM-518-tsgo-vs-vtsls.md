# GM-518: native TypeScript 7 server against vtsls (S17 measure)

## Verdict

- **Speed**: the native arm (B) runs the whole-project semantic pass 11x (robocora-fe) and 3.6x (excalidraw) faster than vtsls (A), and answers the first question in about 0.3 s instead of 7-9 s.
- **Edge parity**: the semantic CALLS/REFERENCES edge sets match on both repos at the (caller, kind, target) level: 212/212 on robocora-fe, 2160 shared of 2165 (A) / 2162 (B) on excalidraw.
- **Overloads: target B >= A is not met on excalidraw.** B binds 216 of 217 overload-target CALLS edges, A binds 219 of 220 (robocora-fe has no overload call sites). They agree on 214 (same ordinal). 6 edges differ, in 3 callers (below): B is probably wrong on 2 sites that it binds to ordinal 0, and unbound on 3 ordinals at one caller.
- Decision for the owner: accept the gap, or open a follow-up on `activeSignature` for calls with an untyped lambda argument and on the FontFaceSet/HTMLElement overloads of `addEventListener`.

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
