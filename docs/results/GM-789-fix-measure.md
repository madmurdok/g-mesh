# GM-789/S13: measurement of the on-demand deferral fix

Measured 2026-12-27. Old = 35f580b6 (release base before the fix), new = e00ca39c (`perf/GM-789-python-pass-gap`; ADR 0050: an OnDemand server defers an empty answer only within 2 s of the last edit). Release builds (`cargo build --release --workspace`, rustup 1.100.1), each in its own detached worktree. pyright 1.1.414 from `PATH`, Intel i7-1068NG7 (8 logical CPUs). Raw logs and scripts: `/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-789/fix-measure/` (`tools/m.sh`, `summary.txt`, `logs/<arm>/`).

## Method

- Same setup as GM-787 end to end: real daemon (`g-mesh deps --json` on a fresh APFS clone of the project at a new path = cold index), `g-mesh status --json` polled every 3 s until `semanticPass.completed`. Python pass = daemon-log line `[python] semantic pass ... in N s`.
- Projects: brushwork = `.data/g-mesh/GM-767/s2-full` (GM-787's copy), `.venv` removed for the no-`.venv` arm; httpie 3.2.4 = `.data/g-mesh/GM-787/httpie`, with and without `.venv`. Trimmed typeshed is the shipped default (the GM-787 "trim, cold" arm), cold cache dir per run.
- Order: per config, old r1, new r1, old r2, new r2. Load gate: 1-min load < 10 before each run.
- Edges: `sqlite3 -readonly index.db`, `edges where source='semantic' and engine='pyright'` joined to nodes, sorted; compared with `diff` against old r1 of the same config, and new r1 against GM-787's `trim` exports.
- Timing: `/usr/bin/time -p` wraps only the `deps` client (the daemon is not its child), so user/sys there are the client's ~0.2 s and say nothing about the pass; the pass's CPU is the summed pyright CPU from `ps` (column "pyright CPU", last sample up to 3 s before completion).
- Machine state: `uptime` at start of the whole set: load 4.0 / 6.8 / 11.1 (1/5/15 min) at the end; the 15-min load was inflated by the two release builds just before (load 27-37 during builds). 1-min load at each run start is in the table. Other sessions were active.

## Results

| project | arm | repeat | Python pass s | edges | edge diff vs old r1 | pyright CPU s | client real/user/sys s | questions | 1-min load at start |
|---|---|---|---:|---:|---|---:|---|---:|---:|
| brushwork no .venv | old | 1 | 30.6 | 500 | - | 43.9 | 10.40/0.21/0.04 | 5687 | 6.85 |
| brushwork no .venv | new | 1 | 14.6 | 500 | identical | 40.6 | 9.06/0.20/0.04 | 4194 | 4.90 |
| brushwork no .venv | old | 2 | 27.9 | 500 | identical | 39.8 | 6.79/0.20/0.05 | 5687 | 7.55 |
| brushwork no .venv | new | 2 | 13.6 | 500 | identical | 34.5 | 6.42/0.19/0.04 | 4225 | 7.02 |
| brushwork .venv | old | 1 | 42.9 | 276 | - | 60.2 | 7.37/0.21/0.04 | 4501 | 5.97 |
| brushwork .venv | new | 1 | 20.3 | 276 | identical | 44.6 | 6.97/0.20/0.04 | 4177 | 4.04 |
| brushwork .venv | old | 2 | 47.3 | 276 | identical | 65.9 | 7.33/0.23/0.04 | 4499 | 3.85 |
| brushwork .venv | new | 2 | 20.5 | 276 | identical | 45.1 | 7.55/0.22/0.04 | 4177 | 5.41 |
| httpie no .venv | old | 1 | 9.3 | 175 | - | 14.4 | 1.17/0.03/0.01 | 775 | 4.54 |
| httpie no .venv | new | 1 | 4.3 | 175 | identical | 12.2 | 0.89/0.02/0.01 | 660 | 3.97 |
| httpie no .venv | old | 2 | 8.4 | 175 | identical | 12.3 | 0.93/0.02/0.01 | 775 | 3.75 |
| httpie no .venv | new | 2 | 4.1 | 175 | identical | 12.0 | 0.90/0.02/0.01 | 665 | 3.85 |
| httpie .venv | old | 1 | 9.4 | 175 | - | 14.2 | 0.92/0.03/0.01 | 750 | 3.79 |
| httpie .venv | new | 1 | 5.2 | 175 | identical | 12.0 | 1.05/0.03/0.01 | 652 | 3.69 |
| httpie .venv | old | 2 | 9.9 | 175 | identical | 14.9 | 1.00/0.02/0.01 | 750 | 3.58 |
| httpie .venv | new | 2 | 5.2 | 175 | identical | 12.4 | 0.99/0.02/0.01 | 655 | 3.78 |

Edges only in one arm: none in any config (all `diff` outputs empty, 8 runs per project config compared with old r1). New r1 is also byte-identical to GM-787's `trim` exports for all four configs. One dry-run arm (brushwork no .venv, new) gave 12.1 s, 500 edges.

The old arm reproduces the GM-789 diagnosis (27.9-30.6 s, 5,687 questions); the new arm asks 26 % fewer questions (about 4,200) and the pass roughly halves.

## Verdict

- Brushwork without `.venv`: the new build's Python pass is 14.6 s and 13.6 s with 500 edges, within the 30 s target (old: 30.6 s and 27.9 s, i.e. at or around the limit under this load). Met, with 2x margin. (The GM-789 prototype measured 12.7-12.8 s on a quieter machine.)
- Edge identity: met. Python semantic edges are identical between old and new in every project/config (brushwork 500 and 276, httpie 175 and 175), and identical to GM-787's recorded sets.
- Also faster elsewhere: brushwork with `.venv` 42.9-47.3 s to 20.3-20.5 s, httpie 8.4-9.9 s to 4.1-5.2 s.

## Limits

Two runs per arm, load 3.6-7.6 with other sessions active (1-min load gate < 10). TypeScript was not measured here (separate check in GM-789).
