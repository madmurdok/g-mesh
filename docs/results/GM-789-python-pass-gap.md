# GM-789/S1: where the Python pass spends its time over the replayed pyright wall

Question (GM-787 follow-up): on brushwork without a `.venv`, with the trimmed
typeshed, the daemon's Python semantic pass took 33.4 s while the GM-787 gate
replay took 22.6 s of pyright wall. Where do the ~11 s go, and can the pass
reach 30 s or less with the same 500 edges?

**Answer: almost all of the gap is one wait.** The plugin asks every site once
in ~13 s, at the replay's pace. 1,514 of those questions get an empty answer
while pyright is still analysing the project in the background (it reports a
`$/progress` token for ~22 s). The bridge does not trust an empty answer from a
busy server: it defers those 1,514 questions until pyright has been quiet for a
whole 2 s settle, then asks them again. The plugin sends nothing for 12.5 s.
All 1,514 second answers are byte-identical to the first (all empty). A
prototype that believes the first empty answer cut the pass from 25.4 s to
12.7 s (two runs), with the same 500 edges (`diff` silent against GM-787's
export).

## 1. Breakdown

Today's runs. Daemon = run B (the real daemon with a logging proxy in front of
pyright, `run B` below). Replay = run D (the same 5,687 requests B sent,
replayed in the same order, 8 in flight, by the GM-779 driver). Times are
seconds from pyright's spawn.

| phase | daemon s (B) | replay s (D) | delta s |
|---|---:|---:|---:|
| spawn, `initialize`, 184 `didOpen`s, first question sent | 0.26 | ~0.3 | 0 |
| first ask of 4,173 distinct sites | 12.88 | 11.3 (all 5,687, repeats included) | +1.6 |
| nothing sent: deferred empty answers wait for pyright's background analysis to end (last `$/progress` at 23.67 s) plus the 2 s settle | **12.54** | 0 (the replay never waits) | **+12.5** |
| second ask of the 1,514 deferred sites | 0.34 | (inside the 11.3) | +0.3 |
| **pass, daemon log `semantic pass ... in`** | **26.6** | **11.6 wall** (`time -p` real 13.07, user 21.08, sys 0.98) | **+15.0** |

Per-second view of B: the plugin sends 4,173 questions in seconds 0-12 at the
replay's rate (8 in flight, p50 11 ms), sends 0 in seconds 13-24 while pyright
publishes 360 diagnostics and 90 progress reports, and sends the last 1,514 in
second 25, answered at 1 ms each. The 8-wide pipeline is never starved during
the asking phases (in-flight count 8 for 12.3 s, 0-7 for ~1 s).

Other candidates, ruled out:

- **More questions than the replay.** The daemon's `questions=5,685/5,687` is
  4,171-4,173 distinct sites plus the 1,514 re-asks. The GM-787 replay sent
  4,259 sites (GM-767's older capture, name-filtered), so the request sets are
  about the same size; the count difference is the re-asks.
- **Plugin overhead.** `g-mesh-plugin-python` used ~0.5 s CPU during the pass;
  the daemon process ~0. The proxy itself costs ~0.8 s (B 26.6 s vs A 25.9 s).
- **Queueing behind TypeScript.** The daemon runs the passes one after another:
  vtsls starts only after the Python pass is committed (daemon log `rt_sent`
  for TypeScript at the Python `rt_vectors` timestamp; other-process CPU 0
  during the Python pass).
- **Start-up, typeshed, file opens.** The first question goes out 0.26 s
  after spawn. Import scan (0.85 s), the `pyright --version` probe and the
  typeshed copy run before the pass timer starts (`rt_sent` to the pass start:
  ~3.0 s here, ~3.9 s in GM-787), so they are not in the 33.4 s.
- **pyright doing more work.** pyright CPU is higher under the daemon (37.6 s vs
  19.6 s for the replay) because the daemon keeps pyright alive while its
  background analysis of all 184 open files finishes; the replay shuts pyright
  down after its last answer. That analysis does not block answers (it runs
  in the background), it only keeps the progress token open, and the deferral
  waits for that.

## 2. Prototype (temporary, reverted)

`plugins/sdk-lsp/src/bridge/pass.rs` line 203, the deferral test
`if empty && !client.quiet_for(budgets.settle) && re_asked.insert(key)`, was
gated behind an env var so the same binary could run both ways. Three runs,
alternated:

| run | deferral | Python pass (daemon log) | questions | pyright edges in DB | vs GM-787 export | load (1 min) start / end |
|---|---|---:|---:|---:|---|---|
| E1 | off | 12.78 s | 4,173 | 500 | identical | 7.6 / 6.7 |
| A2 | on (as shipped) | 25.37 s | 5,687 | 500 | identical | 6.7 / 4.6 |
| E2 | off | 12.65 s | 4,173 | 500 | identical | 4.6 / 4.6 |

The deferral costs 12.6 s of a 25.4 s pass on brushwork, and changes no edge
there. Scaled to GM-787's slower machine state (its pass 33.4 s vs today's
25.4 s for the same binary behaviour), the pass would be ~17 s, under 30 s.

## 3. Fix proposal

**What breaks today.** `ServerReadiness::OnDemand` (python and typescript
manifests) says a server's `$/progress` is "background work rather than a
gate", but only the start-up wait honours that. The per-answer deferral
(GM-309) still reads "a progress token is open" as "the server is busy, an
empty answer may be wrong", so on a cold whole-project pass every empty answer
waits for pyright's whole background analysis.

**Proposed change.** For an on-demand server, the deferral looks at the edit
clock only: an empty answer is deferred if it arrives within one settle (2 s)
of the last `didOpen`/`didChange` (the GM-309 window, where pyright has not yet
noticed the edit), and a deferred question is re-asked once a settle has
passed since that edit, whether or not a progress token is open. Indexed
servers (rust-analyzer, gopls) keep today's rule.

Edit map (worktree `perf/GM-789-python-pass-gap`, line numbers at 51af1eeb):

- `plugins/sdk-lsp/src/client.rs`
  - struct `LspClient` (fields `idle_since` line 172, `on_demand` line 190):
    add `edited_at: Option<Instant>`.
  - `mark_edited` (lines 415-419): also set `edited_at = Some(now)`
    unconditionally (today it only refreshes `idle_since` when no progress is
    open).
  - new `fn may_be_stale(&self, settle) -> bool` next to `quiet_for` (line
    378): on-demand: `edited_at` younger than `settle`; otherwise
    `!quiet_for(settle)`.
  - progress handling (lines 677-720) unchanged.
- `plugins/sdk-lsp/src/bridge/pass.rs` `run_pass`: line 82 (re-queue
  `deferred` when `client.quiet_for(settle)`) and line 203 (defer an empty
  answer when `!client.quiet_for(settle)`) switch to `may_be_stale`.
- `plugins/sdk-lsp/src/config.rs` `ServerReadiness::OnDemand` doc (lines
  ~145-185): it states "skips the start-up quiet period and nothing else";
  rewrite to the new rule. The decision goes to a new ADR in `docs/adr/`.
- `plugins/python/plugin.toml` lines 124-145 (readiness comment).
- Tests (`plugins/sdk-lsp/src/bridge/tests.rs`): a scripted server that keeps a
  progress token open and answers empty: on-demand believes the answer once
  2 s have passed since the last `didOpen`; indexed still defers until quiet.
  The existing GM-309 tests (empty answer right after an edit is re-asked)
  must stay green. Control: revert `may_be_stale` to `!quiet_for` and the
  first test fails.

Expected gain: ~12.5 s on brushwork cold (25.4 s to ~12.7 s today; ~33 s to
~17 s in GM-787's conditions), measured by the prototype above. Risk: an empty
answer pyright gives during background analysis but would correct later would
now be recorded as "no target". On brushwork it never happens (1,514 of 1,514
identical). The fix must be checked on httpie (with and without `.venv`) and
brushwork with `.venv` (edge identity, as in GM-787), and on TypeScript, which
is also on-demand and whose pass would change too.

## 4. Open questions for the owner

1. **Ship the fix in 4.43, or later?** On a fresh project, the Python step
   that links method calls to their definitions makes the user wait twice as
   long as it needs to: brushwork 25 s instead of 13 s today (33 s instead of
   ~17 s on a busy machine).
   - *Fix in 4.43 (Recommended)*: a code change of about 30 lines in the
     shared language-server layer, plus tests and an edge-identity check on
     three projects. Benefit: the step is twice as fast and meets the 30 s
     target. Risk: if pyright on some project gives a wrong "nothing here"
     answer while it is still busy, that call stays unlinked until the next
     edit of the file; not seen on brushwork.
   - *Next release*: no risk now, the 30 s target stays unmet in 4.43.
2. **Should TypeScript get the same change?** TypeScript's language server is
   marked the same way ("answers on demand"), so the change would apply to it
   automatically. Its step takes 5-8 s on brushwork; its share of re-asks was
   not measured here.
   - *Same rule for both, checked on brushwork's TypeScript edges
     (Recommended)*: one rule, simpler code. Risk: a TypeScript edge lost;
     the check catches it before release.
   - *Python only, behind its own setting*: no TypeScript risk, but a second
     setting to explain and keep in step.

## 5. Machine state and method

- Intel i7-1068NG7 (8 logical CPUs), pyright 1.1.414 (`/opt/local/bin`),
  vtsls 0.3.0, release build of branch `perf/GM-789-python-pass-gap`
  (= release-4.43.0 + version bump), rustup 1.100.1. 2026-12-26.
- Load (1-min) at start/end: A 8.0/5.4, B 5.7/4.7, C 4.7/4.5, D 4.5/4.0,
  E1 7.6/6.7, A2 6.7/4.6, E2 4.6/4.6; each run waited for a 1-min load
  under 10. Fewer other sessions than GM-787 (load 5.5-9), so absolute times
  are lower than GM-787's; the ratios are what carries over.
- Runs (same project: copy of `.data/g-mesh/GM-767/s2-full`, `.venv`
  removed, a fresh path per run, an empty trim cache each):
  - A: real daemon, `g-mesh deps --json`, `g-mesh status` polled every 1 s
    until the semantic pass completed; CPU per process class from `ps` every
    second. Python pass 25.87 s, 500 edges identical to GM-787.
  - B: as A, with `pyright-langserver` on `PATH` pointing at a fake pyright
    package whose entry runs GM-767's body proxy (`body_proxy.py`) in front of
    the real server and whose `dist/typeshed-fallback` links the real one, so
    the trim stays on (`stubs kept` logged). Every message logged with a
    timestamp. Python pass 26.64 s, 500 edges identical.
  - C: GM-787's original replay (`GM-779/tools/driver.py`, GM-767 capture,
    `--filter 1`, trimmed typeshed). 12.7 s wall (pass 12.4 s), `time -p`
    real 15.07 / user 22.63 / sys 1.05, 4,259 sites. Same request set as
    GM-787's 22.6 s; the difference is the machine.
  - D: B's capture replayed with a copy of the driver changed to send every
    captured request (`replay.py`), filter off, 8 in flight.
  - E1/A2/E2: the prototype of section 2.
- `time -p` does not apply to the daemon (not a child of the timed command);
  the `ps` CPU columns replace it. Every replay has `user` above `real`
  (computing, not waiting); in B the plugin's 12.5 s gap has pyright busy
  (background analysis) and the plugin idle (~0 CPU), i.e. waiting.
- Raw data and scripts: `/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-789/`
  (`summary.txt`, `summary2.txt`, `logs/<run>/`, `logs/B-capture.jsonl`,
  `logs/D-replayB.*`); analysis scripts `an.py`, `rate.py`, `reask.py` and
  the run scripts were in the session scratchpad and are copied to
  `.data/g-mesh/GM-789/tools/`.
