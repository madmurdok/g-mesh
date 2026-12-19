# GM-767/S2: why the cold Python pass is slow, and how to cut it

Builds on `docs/results/GM-767-python-pass-breakdown.md` (S1). Probed 2026-12-19
with pyright 1.1.414, node v22.23.4, installed g-mesh 4.37.0, on the same
Intel i7-1068NG7 (8 logical CPUs, 32 GB), load 2.5-5 from other sessions.
Raw logs, the replay driver and the CPU profile:
`/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-767/` (`tools-s2/`,
`logs-s2/progress.txt`, `logs-s2/full/drv/*.summary.json`, `*.answers.jsonl`,
`prof-v0.txt`).

## 1. Summary

- **The cost is not type checking.** 82 % of pyright's CPU in the pass goes
  to one step of `textDocument/definition`: when the answer is a declaration
  in a stub file (typeshed's `builtins.pyi`, e.g. `dict.get`, `str.strip`,
  `Path.resolve`), pyright looks for the matching `.py` source of that stub.
  That lookup scans every cached import of the whole program and the stub's
  own import tree, so it costs more the more files the server has loaded.
  Type evaluation and the checker of the 201 open files take under 5 % each.
- **Most questions are wasted.** On the brushwork copy, of 10,639 receiver-call
  questions, 6,125 land in typeshed, 3,694 get no answer, and only 609 land
  in the project. Only the 609 can become edges.
- **Recommended (option A):** skip a receiver-call site when no declaration
  in the index has that method name. Same edges (609 of 609, 1,274 of 1,274
  with a `.venv`), **402 s to 178 s** without a `.venv`, **116 s to 47.5 s**
  with one. A small change in the shared LSP bridge, turned on by the Python
  manifest.
- **Optional follow-up (option B, owner decision):** run 4 pyright servers
  over file shards: 65 s alone, **48.5 s with option A**, for about 1 GB more
  memory in total and three more node processes during the pass.
- The `.venv` does **not** explain GM-754's 482 s: with brushwork's real
  `.venv` the same pass is **3.5 times faster** (116 s).

## 2. Method

1. **Capture.** g-mesh 4.37.0 indexed a fresh copy of brushwork (`s2-full`,
   the S1 copy, 224 `.py`) with a pass-through proxy in front of
   `pyright-langserver` that logged every message body
   (`tools-s2/body_proxy.py`). Same result as S1: 10,639 definition
   questions, 2,961 edges, 391.3 s.
2. **Replay.** `tools-s2/driver.py` starts `pyright-langserver --stdio`
   itself and sends the captured `initialize`, the captured
   `workspace/configuration` answers, the `didOpen`s and the 10,639
   definition requests in the captured order, 8 in flight (the bridge's
   width). Variants change one thing at a time. It records each answer, so
   every variant's answers are compared with the control's.
3. **Control.** `v0-all` replays exactly what g-mesh does: 401.9 s,
   535.6 s pyright CPU, 2.96 GB peak RSS, 486 `publishDiagnostics`. g-mesh
   itself took 388-391 s, so the driver reproduces it within 3 %.
4. **Profile.** `v0-all` ran pyright under `node --cpu-prof`
   (`logs-s2/full/drv/prof-v0.txt`, by `tools-s2/prof.py`).
5. **"In project"** below means an answer location inside the copy and not
   under `.venv/`: the only answers the bridge can turn into an edge.

## 3. Question 1: why one pyright definition costs ~48 ms

### 3.1 What g-mesh sends

From the captured messages and `plugins/python/src/semantic.rs`
(`add_project_settings`, line 279):

- `initialize`: no `initializationOptions` (pyright reads none). Client
  capabilities: `definition`/`implementation` with `linkSupport`,
  `workspace.configuration`, `workDoneProgress`. No
  `--cancellationReceive` argument.
- `workspace/configuration` answer: `python.analysis.typeCheckingMode =
  "basic"`, `python.analysis.exclude` (the walk's ignored dirs), `pythonPath`
  = a path that names no interpreter, and `python.analysis.extraPaths` =
  the project's `.venv` site-packages when it has one.
- `diagnosticMode` is not set, so pyright's default `openFilesOnly` applies.
- `didOpen` of every file with a question (201 of 224), all sent in the
  first 0.2 s, kept open for the whole pass. No `didClose`/re-open churn
  (`LspBridge::sync_documents`, `plugins/sdk-lsp/src/bridge.rs:743`).
- One `textDocument/definition` per receiver-call site
  (`plugins/python/src/extractor/bodies.rs:1012`,
  `OpenSiteKind::ReceiverCall`), questions in file order
  (`questions()`, `plugins/sdk-lsp/src/bridge/questions.rs:140`), 8 in
  flight (`run_pass`, `plugins/sdk-lsp/src/bridge/pass.rs:36`).

### 3.2 Where pyright's CPU goes (profile of `v0-all`, 403.6 s sampled)

| inclusive s | function (pyright-internal.js) | what it is |
|---:|---|---|
| 347.2 | `_runEvaluatorWithCancellationToken` | all request work |
| 332.4 | `getDefinitions` (DefinitionProvider) | the definition requests |
| 329.7 | `getSourcePathsFromStub` | map a stub declaration to its `.py` source |
| 319.5 | `ImportResolver.getSourceFilesFromStub` | the scan described below |
| 157.3 | `_getStubFileImportTree` | the stub's import tree, each node scanned again |
| 51.8 | (garbage collector) | |
| 15.3 | `_checkTypes` / `check` | checking the 201 open files (diagnostics) |

`getSourceFilesFromStub` (read in the installed bundle) loops over
`this._cachedImportResults` (every import resolved so far, for every loaded
file), then probes `fileExists` for a `.py` twin under each import root. It
is called from `DefinitionProvider`'s `resolveDeclarations` for every
declaration whose file is a stub, whatever the definition filter: the
`definition` and `declaration` handlers differ only in the filter applied to
the results afterwards (`PreferSource` / `PreferStubs`). No setting turns
the lookup off.

The cost grows with the number of files the server has loaded. On a 6-file
probe, the 141 questions of `bench.py` cost 2.3 s in a fresh server and
6.0 s after the 38 questions of `api.py` had loaded more modules; in reverse
order `api.py` went from 0.66 s to 3.4 s (`logs-s2/tiny/drv/t4-*`).

### 3.3 Hypotheses ruled out

| hypothesis | probe | result |
|---|---|---|
| checking the open files (`didOpen` makes pyright check them) | `v2-none`: no `didOpen` at all | 389.1 s vs 401.9 s, same 609 project answers. The checker is 15 s of 404. Memory falls from 2.96 to 1.62 GB |
| didOpen/didClose churn | capture | none: 201 opens at start, no closes |
| the 8-wide pipeline | 6-file probe, width 1 vs 8 | 8.5 s vs 8.7 s: pyright answers one request at a time |
| type evaluation of untyped receivers | profile | `getTypeOfExpression`/code flow under 1 % self time |
| `typeCheckingMode` | profile | affects only the 15 s checker |

## 4. Question 2: one core, threads, several servers

- **One thread per server.** pyright-langserver answers every request on
  its main thread. A background analysis worker is created only when the
  client passes a cancellation folder (`createBackgroundAnalysis` returns
  nothing without `getCancellationFolderName()`), and even then it runs
  only the checker, not requests. `--threads` exists only in the `pyright`
  CLI (parallel type checking for the command line), not in the language
  server. The 1.31 cores of S1 are the main thread plus V8's GC helpers.
- **Several servers scale better than linearly.** Each server only loads
  the files it is asked about and their imports, so the stub lookup (3.2)
  scans fewer cached imports.

| variant | wall s | pyright CPU s (sum) | peak RSS (per server, GB) | project answers |
|---|---:|---:|---|---:|
| v0-all (1 server, control) | 401.9 | 535.6 | 2.96 | 609 |
| v4-all-shards4 (4 servers, files split by question count) | 65.3 | 241.8 | 0.68 / 0.69 / 1.48 / 1.09 (sum 3.94) | 609 (same) |
| v5-all-filter-shards4 (4 servers + option A) | 48.5 | 154.4 | 0.62 / 0.50 / 1.23 / 0.80 (sum 3.15) | 609 (same) |

The slowest shard sets the wall time: one shard took 65 s, another 27 s, so
balancing by expected cost rather than by question count would gain more.
The peak sums assume all peaks at once; they are an upper bound.

## 5. Question 3: cheaper request patterns

| pattern | probed? | result |
|---|---|---|
| **skip sites whose method name no project declaration has** | yes | option A below: 60 % fewer questions, no answer lost |
| skip only names of project *functions* (stricter) | computed from `v0-all` answers | 3,188 questions, but loses 6-7 project answers (callables held in attributes, e.g. `self.now`). Rejected |
| `textDocument/declaration` instead of `definition` | pyright source | same code path, same stub lookup (3.2) |
| batching | n/a | LSP has no batch request, and pyright serves one request at a time |
| `references` / call hierarchy per project declaration | no | at least 5,321 requests (one per project function name), each a text search over all files plus the same declaration resolution for every match. Not cheaper on this corpus |
| skip sites the structural pass resolves | n/a | receiver calls get no structural edge (Decision 7 in `bodies.rs`), so there is nothing to skip on that ground |
| order requests by file | already | `questions()` builds the list file by file |

## 6. Question 4: the `.venv` and GM-754's 482 s

brushwork's real tree has `.venv/lib/python3.14/site-packages`: 122 MB,
4,127 `.py`, 288 `.pyi` (anthropic, numpy, PIL, pydantic, rich, typer, ...),
plus an editable install of brushwork itself. Without git-ignored dirs the
tree has the same 224 `.py` as the copy (18 more under `gallery/`, which the
walk excludes).

Replayed with a clone of that `.venv` in the copy and its editable `.pth`
pointed at the copy (the first try, `v6-venv-all`, still pointed at the real
brushwork and is discarded):

| variant | wall s | pyright CPU s | peak RSS GB | project answers |
|---|---:|---:|---:|---:|
| v6b-venv-all | 116.3 | 136.0 | 2.13 | 1,274 |
| v7b-venv-all-filter (option A) | 47.5 | 61.6 | 1.54 | 1,274 (same) |

So the `.venv` makes the pass faster, not slower, and doubles the project
answers (receivers typed through pydantic, anthropic and the like now
resolve). It does not explain 482 s vs 390 s. Which branch of the stub
lookup the `.venv` shortens was not traced. The 482 s run (GM-754,
2026-12-17) was on a 216-file tree two days older, under load 3-5, and its
log does not say whether `extraPaths` was set. That gap stays open. What
the probe does say: brushwork as it is today should take about 2 minutes,
not 6.5, and a project without a `.venv` in its root is the slow case.

## 7. Options

What the user notices in every option: after a cold start, `find_callers`
for a method called through a variable (`store.read_manifest()`) returns
no such callers until the Python pass ends. The numbers below are that wait
on brushwork.

### A. Ask only about method names the project declares (recommended)

Before asking about `x.name()`, the bridge checks whether any declaration in
the index is called `name`. If none is, pyright's answer cannot be a project
declaration, so the question is skipped.

- **Gain:** 10,639 to 4,259 questions. Without a `.venv`: 401.9 to 177.9 s
  (2.3 times faster). With brushwork's `.venv`: 116.3 to 47.5 s (2.4 times).
  Memory unchanged or lower (1.54 vs 2.13 GB with `.venv`).
- **Answers:** identical project answers in all four runs that compare
  (609 = 609 without a `.venv`, 1,274 = 1,274 with one).
- **Risk:** a method that exists only at runtime under a name no
  declaration has (`setattr(obj, "run_" + k, f)`, `__getattr__`) is skipped.
  pyright cannot answer those either, so nothing that works today breaks.
  A callable stored in an attribute (`self.now = now`) is kept as long as
  the index has a node with that name. The implementation must count names
  of every node kind, not only functions (section 5's stricter filter lost 7).
- **Cost:** about 40 lines in the shared bridge plus tests. Opt-in per
  language, so TypeScript and Rust do not change.
- **Not solved:** common names the project also declares (`get` 451 sites,
  `resolve` 218, `strip` 160, `items` 140) still go to pyright and still
  pay the stub lookup.

### B. Several pyright servers over file shards

The bridge starts N servers and gives each one a share of the files.

- **Gain:** 4 servers: 401.9 to 65.3 s alone (6.2 times), 48.5 s with A
  (3.7 times on top of A without a `.venv`; with a `.venv` A alone is
  already 47.5 s, so B adds less there).
- **Cost to the user:** up to ~1 GB more memory during the pass (3.9 GB sum
  of peaks vs 3.0 GB) and up to 4 busy cores instead of 1.3 for a minute.
- **Risk:** the biggest change of the four. `LspBridge` holds one client
  today; it would hold N, each with its own readiness, restarts, budgets and
  open documents, and an incremental pass must go to the server that holds
  the file. N must follow the machine's cores and memory.

### C. Do not open the files (`didOpen`) during the pass

- **Gain:** none in time (389.1 vs 401.9 s). Halves pyright's memory
  (2.96 to 1.62 GB).
- **Risk:** pyright would read files from disk, not the bytes g-mesh
  indexed, so a file edited during the pass could get answers for other
  text. Not worth it for speed. Only worth it if memory becomes the issue.

### D. Keep it as is: "it is pyright"

The cost is a pyright behaviour (the stub lookup in 3.2), not ours, and no
pyright setting avoids it. But our questions are what triggers it: 94 % of
them can never produce an edge. Doing nothing is 6.5 minutes without
callers on a project without a `.venv`.

## 8. Recommendation

Do **A** now. It is small, local to the question list, and keeps every
answer while making the pass 2.3-2.4 times faster on both brushwork setups
(without a `.venv` about 3 minutes instead of 6.5; with one under 1 minute
instead of 2). Decide on **B** separately: it gives another 3.7 times
without a `.venv`, but it is a structural change of the bridge and costs
memory on the user's machine.

### Edit map for A

| # | file:line | function / item | change |
|---|---|---|---|
| 1 | `manifest/src/lib.rs:151` | `SemanticSection` | new `#[serde(default)] receiver_names: bool` (manifest key `receiver_names = "declared"` or a bool `ask_declared_receivers_only`; one name, to be fixed in implement) |
| 2 | `plugins/sdk-lsp/src/config.rs:260`, `:315`, `:373` | `SemanticConfig` field, its default (`false`), copy in the manifest reader | carry the flag; extend the manifest test at `:539` |
| 3 | `plugins/sdk-lsp/src/bridge/questions.rs:140` | `questions()` | build once per pass, lazily like `overloaded` at `:150`/`:170`, the set of `node.name` of every node of every file (`index.files()`, any kind); in the `ReceiverCall \| ReceiverField` arm at `:191`, when the flag is on and `site.name` is not in the set, `continue` |
| 4 | `plugins/sdk-lsp/src/bridge/questions.rs:99` | `Questions` | add a `skipped_names: usize` count; not added to `unanswerable` (a skipped site has no structural edge and nothing to retract) |
| 5 | `plugins/sdk-lsp/src/bridge/pass.rs:794` | `<LspBridge as SemanticEngine>::answer` | log the skipped count next to the existing plan log |
| 6 | `plugins/python/plugin.toml:95` | `[plugin.semantic]` | turn the flag on |
| 7 | `plugins/sdk-lsp/src/bridge/tests.rs` | new tests | site with an unknown name not asked; known name asked; a name known only as a non-function node asked; flag off asks all. Control: removing the `continue` makes the first test fail |
| 8 | `plugins/python/src/census.rs` | `Data.questions` | check whether the census expects the old question count |

Invariants to keep:

- The set is built from the whole index, not from the pass's scope. An
  incremental pass then asks `x.foo()` in an unchanged file once any file
  declares `foo`, exactly as it does today for the files in scope.
- A whole file stays the unit of `max_sites` truncation: the filter runs
  before the per-file budget check, so it only makes files smaller.
- A previously answered site that is now skipped has had its target name
  removed from the index, so its old edge's target is gone too and
  retracting it is correct.

Verify on the brushwork copy (implement/verify slice): edges and their ids
before and after must be identical (2,961), and the pass time should fall to
about 180 s on this machine.

## 9. g-mesh calls used

The g-mesh MCP server here is rooted at the main checkout and offers no
`select_project`, so it was queried there. The branch changes only `docs/`,
so the code is the same.

- `get_file_outline plugins/sdk-lsp/src/lib.rs`: the bridge modules.
- `find_callers questions` (ambiguous), then `find_callers` by
  `symbol_id 91e666...`: one caller, `<LspBridge as SemanticEngine>::answer`
  (`plugins/sdk-lsp/src/bridge/pass.rs:771`). Complete, no `hasMore`.
- `find_definition SdkIndex`: `plugins/sdk/src/index.rs:60`.
- `get_file_outline plugins/sdk/src/index.rs`: `files()`, `entry()`,
  `open_sites()`.
- grep for single known files (`semantic.rs`, `questions.rs`, `pass.rs`,
  `landing.rs`, `bodies.rs`, `config.rs`, `manifest/src/lib.rs`) and for the
  pyright bundle in `/opt/local/lib/node_modules/pyright/dist`.
