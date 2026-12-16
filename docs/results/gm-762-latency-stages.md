# GM-762 S10: D7 re-measured with every stage of a search_code call timed

Input: S8 (`gm-762-latency.md`) measured rerank-on p50 cre 480 ms vs jina 397 ms (x1.21, D7 bound x1.10). S9 (`gm-762-rerank-latency-diagnosis.md`) explained about 31 ms of the 83 ms gap by longer reranker texts and left about 45 ms unattributed. Its probe timed only inside `first_page_reranked`. Question: is the rest in some other stage of the request?

## Verdict

- **No hidden stage.** Every stage outside query embedding, window search, text building and reranker scoring costs under 1 ms per call, and is the same for both models (sum of the other 26 stages: about 2.5 ms in both arms). Transport, MCP parsing, `prepare`, the blocking-pool hop, verdicts, hints, rendering and serialization do not explain any part of the gap.
- **D7 pooled p50: cre 561.2 / jina 556.5 ms = x1.008** (n = 360 per model, 4 arms each). That passes the 1.10 bound. It is not a stable number, though. The arms ran under rising load (1-min load 3.5-3.8 at each arm's start, 5.6-18.1 at its end). Same-model arms spread from 378 to 719 ms, much more than any difference between the models. The four adjacent cre/jina pairs give ratios of 1.07, 1.03, 0.83 and 1.18.
- **The stages that depend on the model, normalized for load** (see *Load-normalized view*): reranker ONNX +32 ms (CRE's pairs have +11% tokens: 3064 vs 2759 per call, as S9 found), query embedding +10 ms (CRE model plus its query prefix), window search +8 ms, text building and tokenizing +2 ms. Normalized end-to-end ratio: **x1.078**.
- S8's remaining ~45 ms is therefore not a code-path cost. Load makes per-token reranker time vary by a factor of 2 between arms (86-179 ms per 1,000 pair tokens). That variance, together with S8's arm order, is enough to explain it.

## Setup

- Code: GM-761 tip `0df97ef6`, with a throwaway worktree `GM-762-probe` built `-p g-mesh --release` (plugins from GM-761's target, seeded by an APFS clone). The instrumentation (`Instant` timers, one JSON line per `search_code` call to `G_MESH_PROBE_LOG`) is saved as `.data/g-mesh/gm762/s10/instrument.patch`. It is not on any branch.
- Driver: S8's `eval/embedding/gm464_latency.py`, copied to `.data/g-mesh/gm762/s10/driver.py`. The only changes are a fixed `HERE` (so the indexed project is still GM-761) and one line per `search_code` call with the wall-clock epoch at send, at receiving the line, and after `json.loads`. Homes are APFS clones of S8's `home-jina` / `home-cre`. Models: the same CRE int8-sq, jina and L6 int8 reranker dirs as S8. `G_MESH_RERANK_MODEL=l6`, NQ 30, 3 timed passes after one untimed warm-up pass, under `caffeinate -i -s`.
- Arms: jina cre cre jina jina cre cre jina. Each arm is a separate driver run, gated by the driver's gate (1-min load < 4 held 30 s, strict, 3 h cap per arm). Every gate opened; the waits were 95-6498 s. 90/90 pages were reordered in every arm, and no call took the `confident` (not reranked) path.
- Script and analysis: `.data/g-mesh/gm762/s10/{run_s10.sh,analyze.py,load_norm.py}`. Results are in `full/`. A short ungated dry run is in `dry/`.

How the stages add up: a call's end-to-end time (the driver's `perf_counter` around `tools/call`, the same number S8 reports) is the exact sum of the stages below. Time before the handler is `pre_gap` (driver write -> shim -> socket -> rmcp parse -> handler entry). Time after it is `post_gap` (handler exit -> rmcp serialize -> socket -> shim -> driver readline). The analysis asserts this sum for every call.

## Per arm

| arm | n | p50 ms | p95 ms | load start/end | `time -p` real/user/sys |
|---|---|---|---|---|---|
| jina-1 | 90 | 719 | 1040 | 3.67/18.08 | 1138.77/0.37/0.52 |
| cre-2 | 90 | 768 | 975 | 3.76/10.94 | 6609.74/0.66/1.42 |
| cre-3 | 90 | 570 | 700 | 3.52/13.79 | 2758.20/0.38/0.61 |
| jina-4 | 90 | 554 | 838 | 3.83/9.82 | 683.79/0.24/0.31 |
| jina-5 | 90 | 635 | 1070 | 3.78/9.43 | 493.38/0.25/0.31 |
| cre-6 | 90 | 526 | 784 | 3.69/8.21 | 2395.53/0.40/0.73 |
| cre-7 | 90 | 446 | 621 | 3.66/7.04 | 189.65/0.23/0.29 |
| jina-8 | 90 | 378 | 534 | 3.70/5.64 | 152.20/0.20/0.25 |

| pooled | n | p50 | p95 | mean |
|---|---|---|---|---|
| jina | 360 | 556.5 | 942.1 | 585.1 |
| cre | 360 | 561.2 | 874.1 | 587.6 |

`time -p` real is mostly the load-gate wait (user + sys under 1.5 s): the driver was waiting, not working. `uptime` for every arm is in `full/summary.txt`.

## Per stage, pooled (ms)

| stage | jina p50 | cre p50 | d p50 | jina mean | cre mean | d mean |
|---|---|---|---|---|---|---|
| pre_gap (driver -> shim -> daemon -> handler) | 0.12 | 0.12 | 0.00 | 0.13 | 0.14 | +0.00 |
| prepare (index wait, freshness) | 0.61 | 0.58 | -0.03 | 0.66 | 0.85 | +0.19 |
| wait_for_embeddings + query_ctx + spawn_blocking queue | 0.03 | 0.03 | -0.00 | 0.04 | 0.04 | -0.00 |
| embed_query | 23.49 | 33.99 | +10.50 | 27.54 | 34.34 | +6.80 |
| window search (`search`, 30 rows) | 129.95 | 117.35 | -12.60 | 134.33 | 126.28 | -8.05 |
| window_texts | 10.13 | 10.54 | +0.40 | 10.97 | 11.40 | +0.43 |
| reranker tokenize | 5.96 | 6.12 | +0.16 | 6.42 | 6.61 | +0.19 |
| reranker tensor build | 0.17 | 0.17 | -0.01 | 0.17 | 0.17 | -0.00 |
| reranker ONNX (30 runs, CHUNK 1) | 388.23 | 387.50 | -0.73 | 403.06 | 406.24 | +3.18 |
| rest of `score`/`order` (blend, glue) | 0.33 | 0.33 | -0.01 | 0.33 | 0.34 | +0.01 |
| reorder, verdicts, hints, page build, drops, other handler glue | 0.11 | 0.09 | -0.01 | 0.11 | 0.10 | -0.02 |
| blocking pool -> async wake | 0.04 | 0.04 | 0.00 | 0.05 | 0.05 | -0.00 |
| render (`response_bound::render`) | 0.02 | 0.02 | 0.00 | 0.02 | 0.02 | -0.00 |
| post_gap (serialize -> shim -> driver) | 0.51 | 0.49 | -0.02 | 0.61 | 0.57 | -0.04 |
| driver parse + bookkeeping | 0.45 | 0.41 | -0.04 | 0.69 | 0.44 | -0.25 |
| **sum of means** | | | | **585.13** | **587.58** | **+2.45** |

Means add up exactly to the end-to-end mean; medians do not, so the d p50 column is a guide only. Pair tokens per call: jina 2759, cre 3064 (+11%), with 30 pairs per call in both arms. Text characters per call: 7279 vs 8000. Response body: 5090 vs 4974 bytes. Every row in this table was measured. The full 31-stage table is in `full/summary.txt`.

## Load-normalized view

Raw pooled numbers depend on which arms happened to run under more load. As a load index per arm, take that arm's median reranker ONNX time per 1,000 pair tokens: 86 (jina-8) to 179 (jina-1). Then divide each call's stage times by its arm's index (reference 134.7):

| stage, load-normalized p50 ms | jina | cre | delta |
|---|---|---|---|
| end to end | 557.6 | 601.4 | +43.7 |
| embed_query | 23.9 | 34.0 | +10.1 |
| window search | 123.9 | 131.9 | +8.0 |
| window_texts | 10.5 | 11.6 | +1.1 |
| reranker tokenize | 5.8 | 6.8 | +0.9 |
| reranker ONNX | 385.6 | 417.4 | +31.8 |
| everything else (raw) | 2.5 | 2.4 | -0.1 |

Normalized D7 ratio: **x1.078**, inside the 1.10 bound. Caveat: the index is the ONNX rate itself, so the normalized ONNX delta is simply CRE's extra tokens by construction; it is not an independent measurement. The other rows are independent of it.

## Did the instrumentation change latency?

There are about 40 `Instant::now` reads and one file append per call. The append happens after the handler's exit timestamp, so it falls in `post_gap`, which is 0.5 ms in total. The lowest-load arms are inside S8's range: jina-8 378 ms (S8 jina arms 366-425), cre-7 446 ms (S8 cre arms 421-516). Any overhead is below about 1 ms, which this run cannot resolve. The higher pooled absolute times (557 vs S8's 397 ms) come from load during the arms (end-of-arm load 5.6-18.1 here, 4.0-6.7 in S8), not from the probe.

## What this means for D7

- Nothing in the request path outside four stages depends on the embedder. The gap consists of reranker ONNX time on CRE's longer texts (~+32 ms), CRE's slower query embedding (~+10 ms), and smaller window-search and text-building differences (~+10 ms), about +44-52 ms at equal load, x1.08.
- S8's x1.21 and this run's raw x1.008 both sit within the arm-to-arm load noise. To pin D7 more tightly than ±10%, the load during an arm must be controlled, not only at its start. The gate checks only the start, and load rose to 5.6-18 during every arm here.
