# GM-787/S2: T2 gate (trimmed typeshed, kept = imported stub distributions)

Question: does pyright, pointed at a copy of its bundled typeshed that holds
`stdlib/` plus only the `stubs/<Dist>` distributions the project imports
(variant T2, `docs/design/GM-779-python-pass-speedup-choice.md` section 9),
return the same project edges as the untrimmed control, and how much faster
is it? Decision rule (owner, section 8): any lost edge -> "ask"; a pass over
30 s with `.venv` is recorded, not a stop; otherwise "ship T2".

**Verdict: ship T2.** 0 project edges lost and 0 new, in all four configs.

Measured 2026-12-22, pyright 1.1.414 (`/opt/local/bin/pyright-langserver`,
typeshed commit `289e5d35...`), Intel i7-1068NG7 (8 logical CPUs). Another
session ran a test suite at the same time (load up to 400 before the arms),
so every arm waited for a 1-minute load under 10 (gate on, not lowered).

## 1. Result

Control = untrimmed (option A as shipped: name filter, `--filter 1`).
T2 = control + `python.analysis.typeshedPaths = [<trimmed copy>]`, nothing
else. Same replayed pyright session per project (4,259 sites sent for
brushwork, 648 for httpie). "Edges" = (site, in-project target) pairs, targets
under `.venv/` excluded, as in GM-779. Load = 1-minute load average at the
start of the arm (end in the raw summaries).

| config | arm | wall s | `time -p` real / user / sys | pyright CPU s | peak RSS MB | edges (sites / pairs) | lost / new | load at start |
|---|---|---:|---|---:|---:|---|---|---:|
| brushwork, no `.venv` | control | 459.7 | 464.8 / 494.5 / 16.1 | 501.0 | 2,615 | 609 / 610 | - | 7.4 |
| brushwork, no `.venv` | **T2** | **22.6** | 26.0 / 40.1 / 1.7 | 35.7 | 633 | 609 / 610 | 0 / 0 | 9.1 |
| brushwork, `.venv` | control | 117.3 | 122.0 / 153.9 / 4.8 | 151.0 | 1,462 | 1,274 / 1,275 | - | 6.6 |
| brushwork, `.venv` | **T2** | **62.5** | 68.2 / 96.1 / 3.7 | 91.4 | 1,061 | 1,274 / 1,275 | 0 / 0 | 9.4 |
| httpie 3.2.4, no `.venv` | control | 52.2 | 53.4 / 73.1 / 2.3 | 74.2 | 887 | 241 / 249 | - | 8.5 |
| httpie 3.2.4, no `.venv` | **T2** | **6.6** | 7.7 / 13.1 / 0.6 | 12.8 | 277 | 241 / 249 | 0 / 0 | 6.8 |
| httpie 3.2.4, `.venv` | control | 55.2 | 56.2 / 76.3 / 2.8 | 78.1 | 1,126 | 241 / 249 | - | 7.7 |
| httpie 3.2.4, `.venv` | **T2** | **7.3** | 8.3 / 14.3 / 0.8 | 14.3 | 294 | 241 / 249 | 0 / 0 | 7.1 |

Every row has `user` at or above `real`: the processes were computing, not
waiting. The 30 s line: brushwork with `.venv` stays at 62.5 s (recorded,
not a stop, per section 8); the other three configs are under 30 s. The
brushwork `.venv` figure is far above the no-`.venv` one because pyright
then also reads the `.venv`'s 1,274-edge worth of third-party sources; T2
removes the typeshed-stubs cost only, not that.

Edge diffs vs the control (`compare.py`): `sites_gone 0, sites_new 0,
sites_changed 0, pairs_gone 0, pairs_new 0` in all four. Lost edges: none, so
no examples to list. Sites answered into third-party typeshed stubs
(non-project answers): brushwork no `.venv` 4 vs 4, httpie no `.venv` 8 vs 8,
both `.venv` configs 0 vs 0 (the kept stubs cover them).

Arm control (the arms differ observably): T2 cuts pyright CPU 14x
(brushwork), 7.9x (httpie) without `.venv`, so the setting reached pyright.

## 2. Kept lists (T2, per section 9.1-9.2)

| project | `.py`/`.pyi` files scanned | files needing the regex fallback | distinct absolute imports | kept (of 201) | scan wall |
|---|---:|---:|---:|---:|---:|
| brushwork | 224 | 0 | 227 | 4 | 9.6 s |
| httpie | 133 | 0 | 171 | 8 | 3.7 s |

- brushwork: `defusedxml`, `psutil`, `tinycss2`, `webencodings` (the last through
  `tinycss2`'s `METADATA.toml` dependency).
- httpie: `PyYAML`, `Pygments`, `colorama`, `defusedxml`, `docutils` (through
  `Pygments`), `pyinstaller`, `requests`, `setuptools`. This includes the
  expected `requests`, `Pygments` and `docutils` (section 9.7's check passed).

The scan times are Python `ast` under heavy machine load (load 15 to 400
while they ran); they are an upper bound for the Rust tree-sitter scan, not a
measurement of it. The trimmed copies are 4.9 MB (brushwork) and 6.4 MB
(httpie).

## 3. Method and caveats

- Walk: `os.walk` with `EXCLUDE_DIRS` (`.venv venv __pycache__ .tox
  .mypy_cache site-packages node_modules`), `.git` skipped. Section 9.7
  names `git ls-files`; the copies measured have no `.git` (brushwork's
  GM-767 copy, a `git archive` of httpie), so `.gitignore` is not applied.
- Imports: `ast` over each file, every `import a.b` and absolute
  `from a.b import x` (level 0), anywhere in the tree.
- Index and match: section 9.2 verbatim (keys from directories and `.pyi`
  files, namespace dirs without `__init__.pyi` expanded one level, a bare
  `import google` keeps every `google.*` distribution, `types-*` dependency
  closure after PEP 503 normalisation).
- Projects: brushwork = GM-767's copy `s2-full` and its captured session
  (`GM-767/logs-s2/full/capture.jsonl`), `.venv` parked for the no-`.venv`
  arms and `--extra-paths <.venv>/lib/python3.14/site-packages` for the
  `.venv` arms (GM-767's v7b setup). httpie = tag **3.2.4** (commit
  `2105caa49bae87c5809c274e407619a0de2639d1`), `.venv` from `uv venv --python
  3.12` + `uv pip install -e .` (requests 2.34.2, Pygments 2.21.0, rich,
  requests-toolbelt, urllib3, charset_normalizer, idna, defusedxml, ...).
- httpie's session was captured through g-mesh 4.37.0 and the body proxy
  (`tools/capture.sh`) on a `.venv`-free copy: 1,328 definition requests, 91
  `didOpen`s. That pass ended incomplete under the load spike (pyright did not
  answer a question about `docs/installation/generate.py` within 10 s; 3
  files unfinished), so those 3 files' questions are not in the replay. Both
  arms replay the same session. The `.venv` httpie arms use
  `--extra-paths <httpie/.venv>/lib/python3.12/site-packages`; the `.venv`
  sits outside the replayed root, so its targets never count as project
  edges.
- Not measured: the Rust implementation (scan, cache, `typeshedPaths` merge),
  a cold typeshed copy cost in the plugin, and a project with a library
  imported only after the pass started (section 9.3, fixed until restart).

## 4. Rerun

Everything under `/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-787/`:

1. `tools/t2_kept.py <root> <out> <label>` builds `typeshed-<label>/` and
   `kept-<label>.json` (run with a Python 3.11+, it uses `tomllib`):
   `httpie/.venv/bin/python tools/t2_kept.py src-copy . httpie`, same for
   `GM-767/s2-full` with label `brushwork`.
2. `tools/capture.sh httpie <src copy> <max wait s>` (httpie capture; stop
   it by hand if the pass reports incomplete).
3. `/usr/bin/python3 -I GM-767/tools-s2/names.py <root> names-httpie.json`.
4. `tools/run_787.sh all` (or `dry`): the eight arms in order, each behind
   the 1-minute-load-under-10 gate, drivers `GM-779/tools/driver.py` and
   `compare.py`. Results: `logs/summary.txt`, `logs/drv/<arm>.{summary.json,
   answers.jsonl,time}`.
