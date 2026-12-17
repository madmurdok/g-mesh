# GM-754: Python receiver-method callers missing (`semanticTier: "absent"`)

Status: diagnosis (S1). Recommendation needs an owner decision (section 6).

## 1. The report

On 2026-11-25 an agent working in brushwork (Python + TypeScript) asked
`find_callers` for `RunStore.read_manifest` (`src/brushwork/runstore.py`) and
got 0 rows with `"provenance":{"language":"python","semanticTier":"absent"}`.
Grep found 8 call sites, all `store.read_manifest()`-style calls through a
variable. The agent then grepped, as the hint told it to.

## 2. What was reproduced (2026-12-17, g-mesh 4.37.0 installed binary)

Driver: a Python script that starts `g-mesh mcp-shim` in the project directory
and speaks MCP over stdin/stdout, so the answer is exactly what an agent gets
(the session's own g-mesh server is rooted at the g-mesh checkout and has no
`select_project`). brushwork itself was only read: no file or git change.

### 2.1 Run A: brushwork, pyright 1.1.414 on `PATH` (`/opt/local/bin`)

Cold start (brushwork had never been indexed on this machine). Load average
2.3 at start, 3-5 during. Driver `real 1211 s`, `user 1.18 s` (it only waits).

| t (s) | call | result |
|---|---|---|
| 0.2 | `find_callers {symbol_name: "RunStore.read_manifest"}` (took 8.7 s: builds the index) | `results: []`, `provenance: {python, absent}`, hint "`provenance`: this language's semantic pass has not finished, so method calls through a variable receiver may be missing; ... Ask again later or grep." |
| 9-490 | same, `answer: "count"`, every 20 s | `total: 0`, `semanticTier: "absent"`, **no hint** (the hint is sent once per session) |
| 509 | same | no `provenance` block: the pass has landed |
| 1211 | `find_callers` rows | **8 rows, all 8 grep sites**: `bench.run_metrics`, `loop._plan_resume`, `session.prepare_resume`, `session.prepare_refine`, `session._open_run`, `LogoMode._load`, `LogoMode.parent_svg`, `LogoMode.replay`; no `provenance`, no gap hint |

`g-mesh status --json` during the wait: `semanticPass.completed: false`,
`owed: ["python","typescript"]`, `failures: []`,
`progress.semantic.currentLanguage: "python"`.

Daemon log (`~/.g-mesh/projects/acfccaad42655c40/daemon.log`):

```
[python] bulk index complete: 216 file(s), 13911 node(s), 39664 edge(s)
g-mesh: python's whole-project semantic pass carries 7908 linked edge(s)
[python] semantic tier: pyright-langserver (pyright 1.1.414, found on PATH)
[python] semantic pass: 216 file(s), 235 node(s)/2829 edge(s) upserted, 0 edge(s) retracted, in 481.797784362s
[typescript] semantic pass: 51 file(s), 387 node(s)/692 edge(s) upserted, 0 edge(s) retracted, in 13.309365789s
g-mesh: python semantic pass over the freshly built index complete
```

So with pyright installed the whole thing works; the receiver callers arrive
about **8.5 minutes** after the first call on a 216-file project (482 s of it
is the pyright pass itself).

### 2.2 Run B: a copy of brushwork's 216 `.py` files, `PATH` without pyright

`PATH=/usr/bin:/bin:/usr/sbin:/sbin`, copy in the scratchpad (a separate
project). Load average 6.9-10.6 (other work on the machine).

- Every `find_callers` for 192 s: `results: []`,
  `provenance: {python, absent}`; the first one carries the same "has not
  finished ... Ask again later or grep" hint, the rest carry no sentence.
- The answer is byte-for-byte the same shape as run A's first 8 minutes:
  **an agent cannot tell "still running" from "never going to run".**
- `g-mesh status --json` does know: `failures: [{language: "python", reason:
  "... the semantic engine could not be started: no usable pyright: pyright
  (PATH): could not run pyright: No such file or directory (os error 2).
  Install it with `npm install -g pyright` ..."}]`.
- Daemon log:

```
[python] the semantic engine could not be started (no usable pyright: ... Install it with `npm install -g pyright` ...) - answering structurally only for the rest of this process's life
g-mesh: the python semantic pass over the freshly built index failed (the plugin reported an incomplete whole-project semantic pass: ...)
```

### 2.3 Evidence for what happened on 2026-11-25

The old machine's daemon logs are gone (`~/.g-mesh` on this machine dates
from today), so the cause is inferred from Claude Code transcripts of the
brushwork project (`~/.claude/projects/-Users-...-brushwork/**/*.jsonl`):

- The reported call: subagent `3af2f611.../agent-a706d59c88aad2e40`, call at
  2026-11-25T14:29:04Z, answer `results: []` + `semanticTier: "absent"` + the
  hint above.
- Every Python-anchored `find_callers`/`find_callees`/`find_references` answer
  recorded in those transcripts from 2026-11-25 to 2026-12-15 (241 answers on
  16 different days) carries `semanticTier: "absent"`; none is without it. A
  pass that was merely running would have landed within minutes (run A:
  8.5 min) and dropped the block.
- pyright and vtsls were installed today: `/opt/local/bin/pyright` birth time
  2026-12-17 02:56:40, shell history `sudo npm i -g @vtsls/language-server
  pyright`.

## 3. Cause

**pyright was not installed** when the call was made, and it stayed that way
for three weeks. The Python plugin then cannot start its semantic engine
(`plugins/python/src/semantic.rs` `resolve` finds no `pyright` on `PATH`), the
SDK answers every semantic pass "incomplete" with the reason, core records the
reason in `language_state.semanticPassError` and keeps the language owed. The
structural tier deliberately emits no edge for `obj.method()` (only an "open
site" for pyright to answer), so `find_callers` has nothing to return.

This is by design ("No pyright at all is not an error", plugin README); the
defect is in what the answer tells the agent.

## 4. Answers to the three questions

**(1) Why absent, and how long until available.** Absent because pyright was
missing (section 3); the pass failed at engine start and was never going to
complete. With pyright installed, the first answer with receiver callers came
**~509 s** after the first call on brushwork (216 Python files; the pyright
pass alone 482 s, load 3-5). During that window the answer is also
`semanticTier: "absent"`, because the `pending` value is only used after a
*workspace reindex* (`provenance::resolve`: `pending` needs a
`semantic_pending` row), not for the first pass after a cold walk.

**(2) Is 0 rows + absent surfaced clearly enough?** No, for three reasons:

1. **The same answer covers two opposite situations.** "Pass running, ask
   again in ~8 min" and "pyright missing, this will never change" are
   identical on the wire. `provenance.rs`'s own doc says `absent` "does not
   say *why*" and points to `g-mesh status`, which an agent does not run.
2. **The one sentence is wrong for the failure case.** "has not finished ...
   Ask again later" sends the agent to retry something that cannot succeed,
   and names no remedy, though core has the exact reason (`npm install -g
   pyright`) in `semanticPassError`.
3. **The sentence is sent once per session.** Every later answer is a bare
   `total: 0` / `results: []` with a small `provenance` object and no words; a
   zero there reads as "no callers".

The 2026-11-25 agent did grep and got the right answer, so the cost was an
extra grep round per question and, more seriously, three weeks in which
nobody learned that pyright was missing.

**(3) Could the structural tier resolve these cases?** Technically yes for
most of brushwork's 8 sites, but it is not recommended now:

| receiver shape | sites | structural inference needed |
|---|---|---|
| parameter annotated with the class (`run: RunStore`) | 3 (`mode.py`) | read the parameter's annotation, resolve the name like an import |
| local from a classmethod factory (`store = RunStore.open(root)`, declared `-> RunStore`) | 4 (`session.py` x3, `bench.py`) | resolve the callee, read its return annotation (incl. `Self`, string annotations), flow-insensitive "last assignment" rule |
| attribute of an annotated object (`ctx.store` where `ctx: LoopContext`, field `store: RunStore`) | 1 (`loop.py`) | field-type lookup on another class |

Risks: this is a small type checker inside the extractor (rebinding,
branches, `Optional[...]`, inheritance: a method declared on a base, imports of
the annotation name, `TYPE_CHECKING` blocks); a wrong structural edge is worse
than a missing one, because it is not flagged; and with pyright present the
two tiers would answer the same site, so the structural edge needs the
`replaces` mechanism Rust uses. pyright already answers all 8 (run A).

## 5. Side observations (not this task's fix)

- **The cold Python pass is slow**: 482 s for 216 files / 2829 edges
  (TypeScript: 13 s for 51 files). That is the length of the "absent" window
  on every cold start. Worth its own measurement task.
- **Log noise**: every `g-mesh status` call logs `g-mesh daemon: connection
  ended: MCP initialization failed: connection closed: initialize request` in
  the daemon log (14 status calls, 14 lines in run A; 4 and 4 in run B).

## 6. Recommendation

**Option A (recommended): say why, on every degraded answer.** Split
`semanticTier: "absent"` by the cause core already stores, and word the hint
for that cause.

- `provenance` gains `"reason"` when the language has a recorded
  `semanticPassError` that is not the "plugin asleep" `NOT_RUN_REASON`:
  `"semanticTier":"absent","reason":"<short reason>"`, where the short reason
  is the error with the plugin's remedy kept (e.g. "no usable pyright ...
  Install it with `npm install -g pyright`"), capped in length.
- Without such an error (first pass still running, or plugin asleep), the
  cold-walk case reads as running: either `semanticTier: "pending"` without
  `since` (reuses the existing value; agents already read it as "ask again in
  a moment"), or `absent` + `"reason":"running"`. Pick one in the implement
  slice; the first changes fewer words, the second keeps `pending` meaning
  strictly "after a reindex".
- Hint wording per cause: failed -> "this language's semantic tier is not
  available (<reason>), so method calls through a variable receiver have no
  edges and will not appear until it is fixed; grep for `.name(`"; running ->
  the current sentence. A failed-cause hint is a different session-hint key
  from the running one, so seeing one does not suppress the other.
- An **empty** page (`results: []` or `total: 0`) with `provenance` always
  carries one short sentence ("0 here is not 'no callers': receiver calls
  are missing"), not only the first time in the session.
- **Decided in the implement slice: running is `absent` + `"reason":"running"`.**
  `pending` keeps meaning strictly "after a reindex": it always carries
  `since`, its files are `pendingFiles` (re-checked by a running pass), and
  `find_implementations`' resumed walk shows only `pending` blocks; reusing it
  for a cold walk would break all three and turn an `absent` block's
  `staleFiles` into `pendingFiles`. With an explicit reason, every `absent`
  block says which cause it is, also on the later answers of a session that
  no longer carry the once-per-session hint; the cost is 19 bytes per
  degraded answer. A failed cause is told from running by `reason` not being
  `"running"`.
- **A reindex swap clears `semanticPassError`** (`storage::language_swap`,
  with `semanticPassAt`). The pass the swap makes owed has not failed yet, so
  the language reads `pending` (with `since` and `pendingFiles`) until that
  pass completes or fails. A failed pass records its error again
  (`record_language_semantic_pass_failure`), which also deletes the
  `semantic_pending` row and keeps the pending files as `staleFiles`, so it
  then reads as failed. `resolve` keeps the order error -> pending; after the
  swap clears the error, the two can no longer meet for one language.
- A failed block with `staleFiles` also carries, once per session under its
  own key, the sentence explaining `staleFiles`, which the unavailable hint
  does not.
- Optionally (cheap, same data): the MCP `instructions` cold-start text names a
  language whose semantic engine failed to start, once per session.

Benefit: the agent learns in the answer itself whether to wait or to grep, and
what to install; the owner learns pyright is missing from the first answer, not
from a three-week trail. Risk: a wire-shape change on four tools
(`find_callers`, `find_callees`, `find_references`, `find_implementations`) that
`the_serialized_shapes_are_exact` pins; a longer hint costs page budget
(`page_reserve` must grow); a stale error (pyright installed, retry still
running) reads as "not available" until the retry completes.

**Option B: hint text only.** Change the one sentence to "... has not finished
or could not start (see `g-mesh status`); a count of 0 does not mean no
callers. Grep for `.name(`." Benefit: one constant, no wire change. Risk: the
agent still cannot tell waiting from broken, and nobody runs `g-mesh status`.

**Option C: structural receiver inference** (section 4, question 3) as a
separate backlog task, measured on a real project first. Benefit: edges without
pyright and without the 8-minute wait. Risk: wrong edges, extractor
complexity, overlap with pyright.

**Not recommended: close without code.** The failure mode reproduces on any
machine without pyright, and the answer misleads.

## 7. Edit map for option A (lines are 1-based, worktree `fix/GM-754-python-receiver-callers`)

Change:

- `core/src/mcp/provenance.rs`
  - `Provenance` 208-239: add `reason: Option<String>` (`skip_serializing_if`).
  - `SemanticTier` 265-276 / `Resolved` 281-288: add the failed cause (e.g.
    `Resolved::Failed { reason }`) and, if chosen, the cold-pass running case.
  - `resolve` 320-336: after "not done", read the language's
    `semanticPassError` (one `SELECT` on `language_state`); error that is not
    `NOT_RUN_REASON` -> failed; else `semantic_pending` row -> pending; else
    running/absent as decided. The order is safe because the reindex swap
    (`core/src/storage/language_swap.rs`, the `language_state` upsert) clears
    `semanticPassError` when it writes the `semantic_pending` row.
  - `page_reserve` 344-350 and `disclose` 357-400: reserve and emit the reason.
  - module doc (top, ~lines 1-175): the "`absent` does not say why" paragraph
    becomes false; rewrite it.
- `core/src/mcp/session_hints.rs` `PROVENANCE` 85-87: split into the running
  and the unavailable sentence, plus the empty-page sentence; register new keys
  in the list near line 248.
- `core/src/mcp/find_callers_callees.rs`: `CallerParts::response` (from 472),
  `handle_callers` (539-661), `CalleeParts::response` (from 677),
  `handle_callees` (718-812): pick the hint by cause; send the empty-page
  sentence whenever the page is empty and `provenance` is present.
- `core/src/mcp/find_references.rs` `ReferenceParts::response` (from 243),
  `handle` (from 308); `core/src/mcp/find_implementations.rs` `handle` (from
  179), `from_root` (from 467), `continued` (from 519): same as above.
- `core/src/storage/state/semantic.rs`: a one-language reader of
  `semanticPassError` next to `semantic_pass_failures` (543); reuse
  `NOT_RUN_REASON` (11).

Read for context only: `core/src/storage/state/languages.rs`
`language_semantic_pass_done` (112-122); `core/src/daemon/semantic.rs`
`record_failure`/`record_not_run`/`record_reason` (~560-584);
`plugins/sdk/src/semantic.rs` `LazyEngine::answer`/`start` (280-333, where the
reason text is made); `core/src/mcp/instructions.rs` `S_PASS`/`S_PASS_ALONE`
(451-458); `core/src/index_health.rs` `semantic_pass_state` (286).

g-mesh calls used for this map: `find_callers provenance::resolve` (6 callers
in 3 files: the four tools' handlers), `find_references
session_hints::PROVENANCE` (11 references in 5 files),
`find_callers record_language_semantic_pass_failure` (only
`daemon::semantic::record_reason` in production).

## 8. Behaviours tests must pin

1. A language with a recorded engine-start failure answers `provenance` with
   `semanticTier: "absent"` and a `reason` containing the remedy text.
2. That answer's hint says the tier is unavailable and to grep; it does not say
   "ask again later".
3. A language whose first pass is owed with no recorded error is disclosed as
   running (per the chosen shape), with the "ask again later" sentence.
4. `NOT_RUN_REASON` (plugin asleep) is disclosed as running, not as failed.
5. A completed pass still discloses nothing (no `provenance` key) even if an
   old error row were present (done wins, as today).
6. An empty page with `provenance` carries the empty-page sentence on every
   call in a session, not only the first; a non-empty page does not.
7. The running and the failed hints use separate session keys: seeing one does
   not suppress the other.
8. `the_serialized_shapes_are_exact` updated for the new field; a page with
   the longest reason still fits its byte budget (`page_reserve`).
9. Python e2e: with no pyright on `PATH` (test sets `PATH` for the daemon),
   `find_callers` on a receiver-called method returns 0 rows, `reason` names
   pyright, and the hint is the unavailable one.

## 9. Repro fixture spec (written by the tests slice)

- **Core unit fixture** (`core/src/mcp/semantic_pending_tests.rs` or
  `provenance.rs` tests): an in-memory index with a `python` language declaring
  `semantic_pass = true`, one method `Store.read` and one caller reaching it
  only through a receiver (no edge); `language_state` rows for the three
  states: no row/no error (running), `semanticPassError = "the semantic engine
  could not be started: no usable pyright ... npm install -g pyright"`
  (failed), `semanticPassError = NOT_RUN_REASON` (asleep). Pins 1-8.
- **Python receiver shapes** (add to
  `plugins/python/conformance/project/pkg/callers.py` and `expect.toml`, run
  with pyright): the two brushwork shapes the fixture lacks today:
  - `def through_a_factory(root: str) -> str: store = Store.open(root); return store.read()`
    where `Store.open` is a `@classmethod` declared `-> "Store"`;
  - `def through_an_annotated_field(ctx: Ctx) -> str: return ctx.store.read()`
    where `Ctx` is a `@dataclass` with field `store: Store`.
  Expected callers of `Store.read`: both functions. (Already covered:
  annotated parameter `through_a_base_annotation`, local from a constructor
  `through_a_variable`.)
- **No-pyright e2e** (behaviour 9): the same fixture project, daemon started
  with a `PATH` holding no `pyright`; only the provenance assertions.

## 10. Candidate control reverts

1. `resolve` ignores `semanticPassError` (always the old `Absent`) -> tests 1, 2
   fail.
2. The failed-cause hint replaced by the old `PROVENANCE` sentence -> test 2
   fails.
3. `NOT_RUN_REASON` treated as failed -> test 4 fails.
4. The empty-page sentence routed through the once-per-session gate -> test 6
   fails.
5. Running and failed hints share one session key -> test 7 fails.
6. `disclose` drops `reason` -> tests 1 and 9 fail.
