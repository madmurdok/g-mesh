# GM-762 S8: D7 latency (jina vs CRE) and M10 re-embed time

Pre-registered rule: `docs/design/GM-759-ship-cre.md` section 4, D7 option a.

## Setup

- Binary: `cargo build --workspace --release` of branch `feat/GM-761-cre-d6-diagnosis`, tip `626690f6` (g-mesh 4.37.0), build 192 s.
- CRE weights: `model.onnx` sha256 `f9ca7aee9eb64da32ee8a10d475d348c4622e3722de4a76e0ab107b1a8490329`, `tokenizer.json` sha256 `91f1def9b9391fdabe028cd3f3fcc4efd34e5d1f08c3bf2de513ebb5911a1854`. Both equal the CRE spec in `core/src/embedding/variant.rs`; computed with `shasum -a 256` before the run. Source: `.data/g-mesh/g-mesh-data/gm761/measure-r3g/quant/q1b/coderankembed-int8-sq-s7/`.
- Reranker: `l6` int8 (model.onnx sha256 `c80a8b34...bf9`, tokenizer `d241a60d...c66`, both equal to the `L6` pin), from `.data/g-mesh/g-mesh-eval-data/v2/stored/models/ms-marco-MiniLM-L6-v2-quint8`.
- Corpus: g-mesh's own index, 21,886 vectors; NQ = 30, 1 warm-up and 3 timed passes (n = 90 per arm), fresh daemon per arm.
- Driver: `eval/embedding/gm464_latency.py` via `.data/g-mesh/gm762/run_latency.sh`. Run dir: `.data/g-mesh/gm762/run-final2` (summary.txt, per-stage `summary.md`, `arms.jsonl`).
- First attempt `run-final` (same script) ended in an error after 1563 s: the default rerank dir held the fp32 L6 (91 MB), which does not match the pinned int8 sizes, so the reranker failed to load and the driver's config check raised. Not a model result; the rerank dir was the only change.

## Machine state

Load gate (1-min load < 4 held 30 s) open before every stage and every arm (waits 25-250 s). Load rises during an arm, so the end-of-arm 1-min load was 4.0-6.7 in the timing stage (10.7 at the end of m10-reembed); the gate does not cover load during an arm. `pmset -g therm`: no thermal or performance warning, CPU_Speed_Limit 100, in every arm. Whole stage under `caffeinate -i -s`.

| stage | uptime at start | `time -p` real/user/sys (s) | uptime at end |
|---|---|---|---|
| prep-jina | load 3.42 5.02 8.67 | 1784.04 / 0.60 / 0.98 | load 6.36 6.88 7.23 |
| m10-reembed | load 3.50 5.68 6.71 | 1208.33 / 0.47 / 0.73 | load 10.74 8.07 7.67 |
| timing (10 arms) | load 3.67 6.00 6.88 | 1283.43 / 2.07 / 2.38 | load 4.49 4.31 4.90 |

user near 0 against real is expected: the driver waits on the daemon. Per-arm uptime lines are in each `summary.md`.

## D7 table (timing stage, rerank = `l6`)

Per arm (n = 90 each):

| arm | p50 ms | p95 ms | first call ms | RSS max MiB | reordered pages |
|---|---|---|---|---|---|
| jina#1 | 408 | 577 | 1146 | 465.8 | 90/90 |
| cre#2 | 512 | 644 | 1131 | 426.5 | 90/90 |
| cre#3 | 421 | 562 | 1087 | 413.3 | 90/90 |
| jina#4 | 366 | 517 | 1151 | 466.5 | 90/90 |
| jina#5 | 425 | 576 | 1089 | 498.0 | 90/90 |
| cre#6 | 516 | 635 | 1115 | 413.8 | 90/90 |
| jina-off#7 | 114 | 124 | 679 | 413.4 | 0/90 |
| cre-off#8 | 122 | 139 | 712 | 356.5 | 0/90 |
| cre-off#9 | 117 | 130 | 723 | 363.6 | 0/90 |
| jina-off#10 | 116 | 135 | 637 | 403.0 | 0/90 |

Pooled:

| arm | n | p50 ms | p95 ms | first call ms (mean) | RSS max MiB (max) |
|---|---|---|---|---|---|
| jina (rerank on) | 270 | 397 | 551 | 1129 | 498.0 |
| cre (rerank on) | 270 | 480 | 632 | 1111 | 426.5 |
| jina-off | 180 | 115 | 133 | 658 | 413.4 |
| cre-off | 180 | 119 | 138 | 718 | 363.6 |

## Verdict against D7 option a

| rule | measured | result |
|---|---|---|
| rerank-on: cre p50 <= jina p50 x 1.10 (436.7) | 480 (x1.209) | FAIL |
| rerank-on: cre p95 <= jina p95 x 1.10 (606.1) | 632 (x1.147) | FAIL |
| rerank-off: cre p50 <= jina p50 + 25 ms (140) | 119 (+4 ms) | pass |
| RSS max cre <= jina + 10 MB | cre 426.5 vs jina 498.0 MiB (rerank-on); 363.6 vs 413.4 (off) | pass |
| first call cre <= jina + 1 s | 1111 vs 1129 ms (-18 ms); off 718 vs 658 (+60 ms) | pass |

The rerank-on arms fail both relative rules with the gate open in every arm. Per the design this is a finding (keep jina as default; ship the variant opt-in only if the owner says so), not a reason to repeat. The direction is consistent across all three pairs (cre 512/421/516 vs jina 408/366/425 ms p50), so it is not one noisy arm; the spread between repeats of one arm (jina 366-425, cre 421-516) is about as large as the gap, which is the noise caveat on the size of the effect.

The expected embedder cost was +10 ms (design section 4, "Expected": +2% on rerank-on p50). The rerank-off pooled p50 gap is +4 ms, in line with that, while the rerank-on gap is +83 ms. The extra cost therefore sits in the stage after embedding, not in the query embedder. The cause was not isolated in this slice (hypothesis only: the CRE stack scores a larger or differently floored candidate set in the rerank stage); it needs its own check before any decision.

Controls (design section 4): rerank-on arms reorder 90/90 pages and off arms 0/90; `top1_qn` differs between jina and cre arms (different top-1 symbols on the first queries), and is identical within an embedder across arms; every arm's rerank outcome file says `loaded` (on) or `off`; stored vectors all carry `jina-embeddings-v2-base-code+int8+structured` (jina arms) or `g-mesh-coderankembed-ft+int8sq+structured` (cre arms), 21,886 each.

## M10: re-embed time

The driver has no separate re-embed timer. The `m10-reembed` stage copies the fully embedded jina home (APFS clone) and starts the daemon with CRE; `ready_s` (daemon start to `index.phase == ready`, including reconcile) = **881.8 s (14.7 min)** for 21,886 vectors (about 25 vectors/s; stage wall 1208 s includes the timed passes). For comparison, the first jina index plus embed from scratch took `ready_s` 1582.3 s (26.4 min) in `prep-jina`, which includes parsing and the semantic pass, not only embedding. Corpus is g-mesh's own repository, not a larger benchmark corpus; load at start 3.18, at end 10.74, so the figure may be inflated by other work on the machine. Its arm also ran p50 630 ms / p95 795 ms (during rising load; not used for D7).
