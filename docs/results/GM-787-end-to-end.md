# GM-787/S11: end-to-end check of the trimmed typeshed (real daemon)

Measured 2026-12-22 on branch `perf/GM-787-python-trimmed-typeshed` (tip 53d0b33f), release build
(`cargo build --release --workspace`, rustup 1.100.1), pyright 1.1.414 from `PATH`, vtsls 0.3.0,
Intel i7-1068NG7 (8 logical CPUs). Raw logs, scripts, edge exports:
`/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-787/e2e/` (`tools/all.sh`, `tools/arm.sh`, `logs/<arm>/`, `summary.txt`).

## Method

- Real daemon: `target/release/g-mesh deps --json` starts a cold daemon on a fresh APFS copy of the project (new path = new index); `g-mesh status --json` is polled every 3 s until `semanticPass.completed` (Python and TypeScript both done). Wall = start of `deps` to that poll, so it includes indexing and the TypeScript pass (6-12 s on brushwork); the Python pass alone is the daemon-log line `semantic pass ... in N s`.
- Projects: brushwork = copy `.data/g-mesh/GM-767/s2-full` (the copy the GM-787 gate used; its tracked files are not touched); no-`.venv` arm = same copy with `.venv` removed. httpie 3.2.4 = `.data/g-mesh/GM-787/httpie`, with and without its `.venv`.
- Baseline arm = the SAME binary with the trim forced into its documented fallback: a `pyright-langserver` shim script first on `PATH` (it execs the real one), so the plugin finds no bundled typeshed beside the entry and logs `pyright runs with its whole bundled typeshed: no bundled typeshed ...`. Everything else (name filter, settings) is identical. It is not a separate release-4.41.0 build.
- Trim cache: an empty `G_MESH_PYTHON_CACHE_DIR` per project/config. "warm" = a second brushwork no-`.venv` run on a new path reusing the first run's cache copy.
- Pyright peak RSS and CPU: `ps` of the daemon's descendants whose command contains `pyright`, every 3 s (`tools/tree.py`); CPU is the last cumulative sample (up to 3 s before completion). `/usr/bin/time -p` does not apply (the daemon is not a child of the timed command); the CPU column replaces it (CPU above wall means the process was computing, not waiting).
- Load gate: each arm waited for 1-min load < 10 (gate on, not lowered); load shown is the 1-min value at arm start.
- Edges: `sqlite3 -readonly index.db` after `g-mesh stop`, rows `edges where source='semantic' and engine='pyright'` joined to nodes (kind, from, to qualified names and files, target line), sorted; arms compared with `diff`.

## Results

| arm | project | venv | wall to all passes done | Python pass (daemon log) | pyright CPU | pyright peak RSS | pyright edges in DB | edge diff vs base | load at start |
|---|---|---|---:|---:|---:|---:|---:|---|---:|
| base | brushwork | no | 297 s | 266.7 s | 345.1 s | 2,621 MB | 500 | - | 7.7 |
| trim, cold | brushwork | no | 57 s | 33.4 s | 49.0 s | 835 MB | 500 | identical | 6.0 |
| trim, warm | brushwork | no | 56 s | 33.5 s | 49.1 s | 838 MB | 500 | identical | 5.5 |
| base | brushwork | yes | 123 s | 95.9 s | 113.3 s | 1,696 MB | 276 | - | 5.3 |
| trim, cold | brushwork | yes | 83 s | 60.1 s | 82.9 s | 1,534 MB | 276 | identical | 4.5 |
| base | httpie | no | 72 s | 68.6 s | 83.9 s | 832 MB | 175 | - | 8.2 |
| trim, cold | httpie | no | 31 s | 20.6 s | 29.9 s | 325 MB | 175 | identical | 9.2 |
| base | httpie | yes | 54 s | 50.5 s | 70.3 s | 1,080 MB | 175 | - | 8.4 |
| trim, cold | httpie | yes | 16 s | 11.4 s | 16.9 s | 387 MB | 175 | identical | 9.0 |

Edge diffs are byte-identical sorted exports (`diff -q` silent) for all four config pairs, and cold vs warm.

## Kept lists (daemon log `stubs kept`)

- brushwork (224 files scanned in 1.0-1.05 s): `defusedxml, psutil, tinycss2, webencodings` (same with and without `.venv`).
- httpie (133 files, 0.1-0.25 s): `PyYAML, Pygments, colorama, defusedxml, docutils, pyinstaller, requests, setuptools`.
- Each trim arm's log has `python.analysis.typeshedPaths = [<cache>/pyright-typeshed/<commit>-<hash>]`; each base arm's log has the whole-bundled-typeshed fallback line. Cold and warm brushwork used the same copy path.

## Verdict per acceptance line

- Cold brushwork, no `.venv`: Python pass done in <=30 s: NOT MET in this run. The Python pass took 33.4 s (33.5 s warm); whole wall 57 s includes indexing and the 8 s TypeScript pass. The gate replay measured 22.6 s of pyright wall; here the pass also includes the plugin's request pipeline and the machine at load 5.5-6 (other sessions active). 609 edges: the DB holds 500 pyright edges, identical to the in-run untrimmed baseline (and to GM-778's 500 for the name-filtered build); 609 is the gate's count of sites, not a DB row count, so the comparison to 609 is by identity with the baseline, not by number. Peak RSS 835 MB <= 3 GB: MET (baseline 2.6 GB).
- Brushwork with `.venv`: 60.1 s Python pass (83 s wall), recorded, not a failure (owner rule). Edges identical to base (276 in the DB; the gate's 1,274 sites are not a DB count either).
- httpie: no project edge lost (175 identical, with and without `.venv`): MET.
- Speed-up from the trim (Python pass): brushwork no-`.venv` 266.7 s to 33.4 s (8x), `.venv` 95.9 to 60.1 s, httpie 68.6 to 20.6 s and 50.5 to 11.4 s; warm start does not change the pass (the trim is cheap: scan ~1 s).

## Limits

One run per arm (cold vs warm agree within 0.3 %), load 4.5-9.2, other sessions active. Baseline is the fallback path of the same build, not release-4.41.0's binary.

## Owner decision (2026-12-22)

"Принять, разбор разрыва — в бэклог (Recommended)": ship at 33.4 s; finding
where the daemon pass spends the ~11 s over the replayed pyright wall is a
separate backlog task.
