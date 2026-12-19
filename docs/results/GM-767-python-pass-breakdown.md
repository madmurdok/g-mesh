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
