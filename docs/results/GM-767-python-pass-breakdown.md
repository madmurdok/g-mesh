# GM-767/S1: where the cold Python semantic pass spends its time

Measured 2026-12-19, installed g-mesh 4.37.0, pyright 1.1.414, node v22.23.4, vtsls for TypeScript.
Machine: Intel i7-1068NG7, 8 logical CPUs, 32 GB. Raw logs, scripts and ps samples:
`/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-767/` (`logs/<run>/`, `tools/`, `summary.txt`).

## Method

- Project: a copy of brushwork made from `git ls-files -co --exclude-standard` (224 `.py`, 55 TS/JS files). It has no `.git`, no `.venv` and no caches, so pyright had no third-party site-packages to resolve (the 482 s run in GM-754 section 2.1 had the real `.venv`).
- Cold start: a new path per run, so each run builds a fresh index. `g-mesh deps --json` starts the daemon, then `g-mesh status --json` is polled in the script until `semanticPass.completed`.
- Timing: `G_MESH_EDIT_TIMING=1` makes the daemon and plugins log `lsp_synced` / `lsp_answered` (questions, answers, max and p50 request latency) / `lsp_done`, plus the usual `semantic pass ... in Ns` line.
- Request kinds: run `py-a` put a logging pass-through proxy in front of `pyright-langserver` (PATH wrapper) that records every JSON-RPC message with its timestamp. Run `py-b` had no proxy.
- CPU: `ps -o pid,ppid,pcpu,cputime,utime,stime,rss` of the daemon's whole process tree every 10 s (own sampler, not other sessions' pyright processes).

## Results

| | py-a (proxy) | py-b (no proxy) | TS-only copy |
|---|---|---|---|
| files in pass / edges upserted | 224 / 2961 | 224 / 2961 | 51 / 745 |
| pass wall (daemon log) | 388.5 s | 391.2 s | 4.6 s |
| wall to "completed" seen by script | 405 s | 410 s | 12 s |
| language-server CPU user + sys | 501.6 + 8.5 = 510.1 s | 502.6 + 8.2 = 510.8 s | vtsls tsserver 9.6 + 0.55 = 10.15 s (+1.6 s vtsls wrapper) |
| CPU / pass wall | 1.31 | 1.31 | about 2.2 |
| mean pcpu of server over samples | 125 % (384 of 404 s above 80 %, 10 s below 10 %) | 125 % | n/a (one 10 s sample) |
| LSP requests sent | 10 639 `textDocument/definition`, 201 `didOpen`, 1 `initialize` | 10 637 questions | 4 992 questions |
| requests per second | 27 | 27 | about 1 100 |
| server CPU per request | 48 ms | 48 ms | 2 ms |
| request latency (send to reply) | p50 44 ms, p90 1.16 s, p99 2.73 s, max 6.7 s, mean 292 ms | p50 44 ms, max 6.7 s | p50 1 ms, max 2.0 s |
| requests in flight | mean 8.4, queue never empty: busy 388.4 of 388.5 s | n/a | n/a |
| failed / ContentModified / unanswered | 0 / 0 / 12 (see below) | 0 / 0 | 0 / 0 |
| pyright peak RSS | 2.9 GB | 2.9 GB | tsserver 0.36 GB |
| other CPU in the pass (daemon / plugin / proxy) | 6.9 / 2.7 / 2.9 s | 6.4 / 2.9 s | 0.65 / 0.6 s |
| load average 1 min at start / end / max sampled | 2.4 / 2.9 / 5.5 | 2.6 / 3.6 / 4.4 | 3.6 / 3.3 / 3.6 |

The TypeScript pass inside the full brushwork copy (after Python) also took about 5 s (4.99 s, 5.07 s) and 5 240 requests, not 13 s; the 13 s of GM-754 was measured under load 3-5 with the daemon doing other work.

Pyright request count by kind: every question the bridge sends is one `textDocument/definition` at one reference site (10 639), plus one `didOpen` per file (201, all in the first 0.2 s) and one `initialize`. No `hover` or `implementation` requests (the manifest's `overload_disambiguation = "hover"` was never triggered here, and `implementation_kinds` is empty). Server-to-client traffic: 485 `publishDiagnostics`, 118 `$/progress`, 2 `workspace/configuration`.

Definition requests per minute of the pass: 629, 723, 1801, 446, 488, 337, 6215 (the last, partial minute holds many cheap answers). So the rate is not uniform, but the server stays at about 130 % CPU in every window (series in `logs/py-a/analysis.txt`).

## Where the time goes

Inside pyright, on CPU. The pyright node process used 510 s of CPU in a 388-391 s pass (1.31 cores, above 80 % CPU in 384 of 404 sampled seconds). The machine had 8 cores and load 2.4-5.5, so it was not starved. Our side is not the limit: the plugin keeps the 8-wide request pipeline full for the whole pass (queue never empty, 388.4 s busy of 388.5 s, mean 8.4 in flight), the plugin and daemon together used under 10 s of CPU, and there are no waits or idle periods (0 s with no request in flight; pyright under 10 % CPU in 10 s of 404). The request pattern is one definition request per reference site, 10 639 of them, about 48 ms of pyright CPU each, against 2 ms per request for tsserver. TypeScript is fast because the same kind of request costs about 24 times less server CPU, not because it gets fewer or serialized ones (it gets about half as many). Adding the proxy changed nothing measurable (388.5 s vs 391.2 s).

Why one pyright definition costs 48 ms (type evaluation of untyped receivers, checking of the whole files that `didOpen` makes it analyze, background diagnostics) was not measured, see below.

## Not measured

- The cause inside pyright (which requests are slow, whether the 485 diagnostics passes or the 118 progress tokens take the CPU, effect of `didOpen` of all 201 files at once). Needs pyright's own `--stats`/tracing or a CPU profile of the node process; no code or config change was made. Per-request CPU is only an average (total CPU / requests), and CPU is process-wide, so it cannot be attributed to request kinds (only one kind exists in volume anyway).
- The 482 s of GM-754 vs 388-391 s here. Differences: this copy has no `.venv`, 224 vs 216 indexed files, load 2.4-5.5 in both. Not separated; a third run with `.venv` copied in would tell.
- User vs sys is from `ps` utime/stime, sampled every 10 s; CPU of the last under-10 s before stop is included because the script waits one sample after completion. `ps` CPU of pyright at the first sample was already cumulative, so totals are whole-process.
- 12 requests in the proxy log have no matching reply (id reuse or cancelled by the bridge near the end); this also inflates the "max in flight" the proxy computed (20), the log's own mean in flight 8.4 and the bridge's width of 8 are the trustworthy numbers.
- Only two Python runs on one machine at similar load; both agree within 1 %.

## GM-778: after the name filter

Measured 2026-12-19 (GM-778/S9), debug builds of both arms (`cargo build --workspace`, rustup 1.97.1), pyright 1.1.414 from PATH, the same brushwork copy as S1 (`pycopy-b`, 224 `.py`, no `.venv`). Raw logs, scripts and edge exports: `/Users/valentin/Projects/ClaudeProjects/.data/g-mesh/GM-778/` (`full/<run>/`, `tools/measure.sh`).

- Before: detached worktree at a338b958 (`skip_undeclared_receiver_names` absent). After: task branch tip 7413e8de (`= true` in `plugins/python/plugin.toml`).
- Each arm runs its own plugin: the daemon log of the after runs has `[python] 6255 receiver site(s) whose name no indexed node has were not asked`, the before runs have no such line; the plugin process in `ps-samples.txt` is `<arm worktree>/target/debug/g-mesh-plugin-python`; each g-mesh binary embeds its own worktree's `plugins/` path (`strings`), and `~/.g-mesh/plugins` does not exist.
- Cold: a fresh copy of the project at a new path per run (a new index), `g-mesh deps --json`, then `status --json` polled until `semanticPass.completed`. Interleaved b1, a1, b2, a2.

| arm | run | wall (daemon log) | pyright CPU user+sys | definition requests | skipped | semantic edges (upserted / pyright edges in DB) |
|---|---|---|---|---|---|---|
| before | b1 | 534.3 s | 641.5 + 12.1 = 653.6 s | 10 639 | 0 | 2961 / 501 |
| after | a1 | 281.8 s | 346.0 + 8.3 = 354.3 s | 4 325 | 6255 | 2960 / 500 |
| before | b2 | 624.0 s | 722.3 + 16.1 = 738.4 s | 10 639 | 0 | 2961 / 501 |
| after | a2 | 280.2 s | 338.5 + 8.0 = 346.5 s | 4 325 | 6255 | 2960 / 500 |

Median (two runs, so the mean): wall 579.1 s before, 281.0 s after; pyright CPU 696.0 s before, 350.4 s after. Requests fall 10 639 to 4 325 (-59 %): 6 314 fewer, against 6 255 skipped sites; the 59 difference was not investigated. Pyright peak RSS 2.7-2.9 GB before, 2.6-2.7 GB after.

### Edge sets

Exported with `sqlite3 -readonly` after `g-mesh stop`: `select id ... from edges where source='semantic' and engine='pyright' order by id` (`edge-ids.txt`), plus a readable form with from/to node kind, qualified name, file and line (`edges-full.txt`).

- b1 vs b2: identical (501 edges). a1 vs a2: identical (500 edges). So ids are stable across runs and paths.
- before vs after: NOT identical. After has 500 edges, before 501; the diff is exactly one edge, missing after (none added):
  `eeef64726206f2ad0074959c8d462e0b CALLS LoopBudget.max_tokens_for_attempt (src/brushwork/loop.py) -> LoopBudget.__init__ (src/brushwork/loop.py:236)`.
  Cause: the call is `now = self._clock()` (loop.py:270), where `self._clock = clock` is assigned in `__init__` (loop.py:248). `_clock` is an attribute assignment, not a node, so no node is named `_clock` and the site is skipped. This is the documented caveat of the filter (a callable stored in an attribute). The log's upserted count drops the same way, 2961 to 2960 edges and 241 to 240 nodes.
- S1's claim "no edge lost in the probes" therefore holds only up to this one attribute-callable edge on this project.

### Machine state

Intel i7-1068NG7, 8 logical CPUs, 32 GB. The machine was NOT quiet: other sessions' work (a Godot test run at 99 % CPU, Spotlight `mds`) pushed the load far above S1's 2.4-5.5.

| run | uptime before (load 1/5/15 min) | 1 min load max sampled during the run |
|---|---|---|
| b1 | 14:21 up 2 d 14:03, 3.27 4.31 8.03 | 62.6 |
| a1 | 14:31, 36.78 21.60 13.74 | 36.8 |
| b2 | 14:37, 6.44 11.83 11.67 | 63.4 |
| a2 | 14:48, 5.05 14.05 13.74 | 14.0 |

The before wall times (534 s, 624 s) are well above S1's 388-391 s (installed release build, load 2.4-5.5); the debug plugin and the load both differ, so the wall ratio (0.49) mixes the filter with load. CPU time is less sensitive to load and gives the same picture: 696 s to 350 s (0.50). The two after runs agree within 1 % in wall and 2.5 % in CPU even though a1 started at load 36.8; the before runs differ by 17 %. Not measured: a release build, a quiet machine, a project with `.venv`.
