# GM-779/S1: three cheap checks before option B

Question: can the cold Python pass on brushwork (no `.venv`) finish its
receiver-call questions in at most 30 s, with the same 609 project answers
and at most 3 GB peak RAM, without running several pyright servers
(option B of `docs/design/GM-767-python-pass-speedup.md`, section 7)?

Measured 2026-12-21 with pyright 1.1.414 (`/opt/local/lib/node_modules/pyright`,
the one the plugin finds on `PATH`), node v22.23.4, on the Intel
i7-1068NG7 (8 logical CPUs, 32 GB). Other sessions were building Rust at the
same time (load up to ~300), so every arm waited for a 1-minute load under 10
before starting (see "Machine state").

## 1. Result

| arm | what changes | sites sent | wall s | pyright CPU s | `time -p` real / user / sys | peak RSS MB | project answers | diff vs 609 |
|---|---|---:|---:|---:|---|---:|---:|---|
| base2 (control) | option A, unmodified pyright | 4,259 | 297.7 | 377.3 | 301.4 / 371.5 / 11.7 | 2,568 | 609 (610 pairs) | identical |
| c3a | `getSourceFilesFromStub` returns `[]` | 4,259 | 33.7 | 51.8 | 40.2 / 57.8 / 3.0 | 571 | 609 | identical |
| c3b | `_isStubThatShouldBeMappedToImplementation` returns false | 4,259 | **23.9** | 34.9 | 26.9 / 37.0 / 2.1 | 695 | 609 | identical |
| c2a | config: `useLibraryCodeForTypes: false`, empty `stubPath`, `extraPaths: []` | 4,259 | 325.2 | 424.5 | 328.2 / 416.7 / 13.1 | 2,533 | 609 | identical |
| c2b | c2a + `typeshedPaths` = typeshed with `stdlib/` only (third-party `stubs/` empty) | 4,259 | **15.2** | 25.3 | 17.9 / 27.8 / 1.4 | 575 | 609 | identical |
| h3-prune | option A + import-closure pruning, unmodified pyright | 2,787 | 284.5 | 358.2 | 287.4 / 351.6 / 11.1 | 2,529 | 609 | identical |
| c3b-prune | c3b + pruning | 2,787 | **14.6** | 22.7 | 17.2 / 25.3 / 1.4 | 677 | 609 | identical |
| base1 (discarded) | same as base2 | 4,259 | 776.9 | 631.5 | 783.6 / 622.9 / 21.4 | 2,592 | 609 | identical |

"Project answers" counts sites whose definition answer lands in the copy
(not under `.venv/`), the only answers the bridge turns into edges. "Diff"
compares every arm's (site, target) set with GM-767's `v1-all-filter` (the
609 baseline) and with base1: in every arm **0 sites gone, 0 new, 0 changed,
0 pairs gone or new**. Wall time includes server start and the `didOpen`s.

Non-project answers moved in one arm only: c2b answers 1,716 sites with
nothing (base2: 1,705) and 1,934 with typeshed (base2: 1,945): 11 answers
that landed in typeshed's third-party stubs now get none. c3a and c3b answer
exactly like base2 at that level too (1,705 empty, 1,945 typeshed).

### Machine state

- base1 started at load 8.5, then the load climbed to ~300 during the run
  (other sessions' Rust builds): 776.9 s, discarded. A first attempt the same
  day (load 285 at start) hit the 600 s cap after 1,601 answers.
- base2 ran last, at load 7.2 to 5.9: the valid control. It is slower than
  GM-767's 177.9 s for the same replay (load 3-4 then); the machine was still
  busier (5-minute load 11, 15-minute 31).
- All other arms started at a 1-minute load of 8-10 (the gate) with
  `user` close to or above `real`, so they were computing, not waiting.
  The arm-vs-control ratios are the robust number, more than the absolute
  seconds: c3b is 12x less pyright CPU than base2, c2b 15x, c3b-prune 17x.

## 2. Check 1: stub short-circuit (C3)

`getSourceFilesFromStub` has one caller, `SourceMapper._isStubThatShouldBeMappedToImplementation`.
Two patches of a copy of `dist/pyright-internal.js`:

- **c3a** (as the brainstorm proposed): `getSourceFilesFromStub(e,t,a){return[];...`.
  The mapper then believes every stub should be mapped and finds no source,
  which still walks some of the mapper's paths: 33.7 s.
- **c3b** (the H1 patch point): `_isStubThatShouldBeMappedToImplementation(e){return!1&&...`.
  A stub declaration is returned as is, the same as pyright's own
  `preferStubs`: 23.9 s, under the 30 s target alone.

`textDocument/declaration` does not reach `preferStubs`: pyright's
`DefinitionProvider` always builds its source mapper without it and only
filters the result afterwards, so no unmodified request avoids the lookup.

## 3. Check 2: configuration only (C2)

- Pointing the library search at nothing (c2a) does **not** help: 325 s.
  The plugin already passes a fake `pythonPath`
  (`g-mesh-no-python-interpreter`), so there is no interpreter search path to
  remove.
- Dropping typeshed's **third-party** stubs (c2b; `stdlib/` kept whole) cuts
  the pass to 15.2 s on unmodified pyright. So the stub-to-source lookup's
  cost comes from the import roots under `typeshed-fallback/stubs/`
  (23 MB, 201 packages), which `getImportRoots` probes for every
  stub answer.
- Not separated: whether c2b needs c2a's settings at all, or the trimmed
  typeshed alone is enough. One more arm answers it.
- Risk of c2b, not measured here: with a `.venv`, a third-party package that
  ships no types of its own (typeshed `stubs/` covers e.g. `requests`,
  `PyYAML`, `six`) loses its stub types, so receivers typed through it may
  resolve differently. On brushwork without a `.venv` it changed no project
  answer. Brushwork with its `.venv` (1,274 answers in GM-767) was not rerun.

## 4. Check 3: import-closure pruning (C14/H3)

Rule: ask about `x.name()` in file F only if some file in F's transitive
import closure (F included) declares or binds `name` (option A's name rules,
per file). Closures from g-mesh's import graph of the copy
(`g-mesh deps --json`, 1,004 Python file edges, GM-767's capture).

| graph | closure size p50 / mean / max (of 201 files) | option-A sites | kept | pruned | of the 609 lost |
|---|---|---:|---:|---:|---:|
| g-mesh's import edges only | 38 / 46.2 / 109 | 4,259 | 2,761 | 1,498 (35 %) | **17** |
| + same-directory imports and parent `__init__.py` | 38 / 48.3 / 111 | 4,259 | 2,787 | 1,472 (35 %) | **0** |

The 17 lost with g-mesh's graph as it is are all calls into
`tests/loop_fakes.py` from `tests/test_loop.py`, `test_loop_persistence.py`
and `test_resume.py` (`executed`, `sha`, `event_types`): those files say
`from loop_fakes import ...`, which pyright resolves against the importing
file's own directory and g-mesh records as external, with no edge. Adding
that one resolution rule (40 edges) brings the loss to 0 and every one of the
609 targets inside its site's closure. Pruning is therefore sound only with
an import graph that resolves like pyright; a production version needs that
rule, and any other pyright import root g-mesh does not model would lose
edges silently.

Measured effect (the second row's site list): 4,259 to 2,787 questions,
297.7 to 284.5 s on unmodified pyright. The pruned sites are mostly cheap
ones (`split` 243 to 0, `iterdir` 115 to 1); the expensive common names stay
(`get` 504 to 249, `resolve` 248 to 232). Alone it is far from the target;
on top of c3b it takes 23.9 to 14.6 s.

## 5. Reading

Two checks reach the target alone on brushwork without a `.venv`, with the
same 609 answers and under 0.7 GB peak RSS (base2: 2.6 GB): the stub
short-circuit in a patched pyright (c3b, 23.9 s; c3a 33.7 s) and, on
unmodified pyright, a typeshed without its third-party `stubs/` (c2b,
15.2 s). Both remove the same cost (the stub-to-source lookup over many
import roots), by 12-15x in pyright CPU, which is far more than option B's
4 servers gave (6.2x for ~1 GB more). Import-closure pruning is sound only
with a same-directory import rule g-mesh does not have, and cuts 4 %
of the time on its own. On these numbers option B no longer looks needed for
brushwork: its gain is smaller than either cheap fix and it costs memory and
cores. What is still open before a design choice: c2b's effect with a real
`.venv` (lost third-party stub types, and its time there), whether the
trimmed typeshed alone suffices without c2a's settings, and, for c3b, the
cost of shipping or hooking a patched pyright (version pinning, a
`--require` hook versus a vendored bundle).

## 6. How to rerun

Everything lives in
`/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-779/` and reuses
GM-767's capture (`GM-767/logs-s2/full/capture.jsonl`, the copy
`GM-767/s2-full`, option A's `GM-767/tools-s2/names.json`).

1. `tools/driver.py`: GM-767's replay driver plus `PYRIGHT_LS` (server
   entry point), `--analysis-json` (merged into the captured
   `workspace/configuration` analysis settings) and `--sites` (a JSON list of
   `[uri, line, character]` to keep).
2. `pyright-c3a/`, `pyright-c3b/`: APFS clones of the installed package with
   the one-line patches of section 2 (each applied with an exact-match
   assert; the installed `pyright-internal.js` is unchanged, sha1
   `451b0e844503d118f6bcc25004426a4afee1b6c4`).
3. `typeshed-stdlib/`: `typeshed-fallback/stdlib` and `commit.txt`, with an
   empty `stubs/`. `empty-stubs/`: empty `stubPath`.
4. `tools/closure.py <deps.json> <capture.jsonl> <names.json> <answers.jsonl> <out> [--local-dir] [--init-parents]`:
   check 3's counts and the kept-site list (`logs/kept-sites-local.json`).
5. `tools/compare.py <root> <reference answers> <arm answers>`: the edge diff.
6. `tools/run_779.sh all`: every arm in order, each behind the load gate,
   `--filter 1` (option A), 1,500 s cap, the copy's `.venv` moved aside for
   the run and put back on exit. Results: `logs/summary.txt`,
   `logs/drv/<arm>.{summary.json,answers.jsonl,time}`; the discarded first
   attempt is in `logs/try1/`.
