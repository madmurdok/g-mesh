# GM-735: learned NL no-match verdict vs F4 on v2 held-out (measure, S19)

Design: [`docs/design/GM-735-nl-verdict-port.md`](../design/GM-735-nl-verdict-port.md), section 4 "Decision
rule" and "Owner decisions" (Q1: v2 held-out, read once at beta 20; Q2: per-language thresholds; Q3: a
failing language goes to the owner, no fallback, no re-tuning).

## Verdict

| criterion | result | pass |
|---|---|---|
| 2: pooled NL dCW (CW pos + CW absent), one-sided 95% upper bound < 0 | **-16.97 pts**, upper bound **-14.32** | **yes** |
| 3: misled delta <= +3 pts, go | -22.39 [-34.33, -10.45] | yes |
| 3: misled delta <= +3 pts, python | -4.00 [-14.00, +8.00] | yes |
| 3: misled delta <= +3 pts, rust | -8.16 [-20.41, +2.04] | yes |
| 3: misled delta <= +3 pts, typescript | **+24.32 [+13.51, +36.49]** | **no** |

TypeScript fails criterion 3. Per Q3 the result goes to the owner; this slice switched nothing to F4 and
changed no threshold.

## Method

- Script: `eval/embedding/gm735_nl_verdict_measure.py --work <v2 work> --side fit|heldout` (new in this slice).
- Model: the shipped constants, parsed from `core/src/mcp/nl_verdict_model.rs` (no refit). The script stops
  unless the stack constants are jina / l6 / K 30 / beta = `SHIPPED_CE['l6']['betas']['jina']` (20) and the CE
  sha256 equals `STACK_CE_SHA256`. Every v2 NL row's z and verdict (1,652 rows) are checked against
  `core/src/mcp/testdata/nl_verdict_parity.json`: max |dz| 0.0, 0 verdict mismatches.
- F4: `gm461_learned_verdict.arm_outs(..., beta=20)`, the code path GM-461 / GM-759 used for F4 (blend order,
  shipped floors on the cosine-top row's language). The model arm is the same outcomes with the verdict
  replaced (`as_verdict`): refuse when z < threshold of the shown row's language.
- Paired bootstrap, 10,000 resamples, seed 735 (`rerank_eval` splitmix draws).
  - dCW: `rerank_eval.gates`' `cw` (per-query paired CW indicator over NL held-out positives and absent
    queries, languages weighted equally, resampled within query language); upper bound = 95th percentile.
  - Misled per query language: paired per-query delta over rank-1 positives with a verdict in both arms;
    95% interval = 2.5 / 97.5 percentiles, each language bootstrapped with seed 735.
  - Languages in criterion 3 and in the tables are the query's language (as GM-461 T5); thresholds are keyed
    by the shown row's language.
- Machine: load 3.8-4.2 at start; FIT run `real 8.84 user 5.32 sys 1.36`, held-out `real 5.36 user 4.58
  sys 0.76` (CPU-bound, CE logits from the Rust-scored cache `rerank_cache_gm700_rust`).

## FIT dry run (before held-out was read)

Same script, `--side fit` (807 NL queries). Kept right tops per shown-row language, F4 vs model, reproduce the
export's targets: go 39 / 39, python 46 / 46, rust 42 / 42, typescript 31 / 31 (of 57 / 59 / 46 / 50 right
tops). Misled delta 0.0 in every language, as the matched thresholds guarantee. FIT dCW -17.38 pts
[-19.93, -14.83]. 255 FIT NL verdicts differ between the arms. No bug was found; held-out was then run once
and not rerun.

## Held-out (845 NL queries, read once)

Counts (`rerank_eval.gm434`, unweighted; dCW above is language-weighted):

| group | misled F4 | misled model | CW pos F4 | CW pos model | CW abs F4 | CW abs model |
|---|---|---|---|---|---|---|
| pooled | 57/240 (23.8%) | 54/240 (22.5%) | 299/681 (43.9%) | 173/681 (25.4%) | 37/164 (22.6%) | 19/164 (11.6%) |
| go | 24/67 (35.8%) | 9/67 (13.4%) | 79/184 (42.9%) | 56/184 (30.4%) | 4/41 (9.8%) | 5/41 (12.2%) |
| python | 13/50 (26.0%) | 11/50 (22.0%) | 58/155 (37.4%) | 40/155 (25.8%) | 9/40 (22.5%) | 1/40 (2.5%) |
| rust | 9/49 (18.4%) | 5/49 (10.2%) | 93/161 (57.8%) | 66/161 (41.0%) | 17/45 (37.8%) | 12/45 (26.7%) |
| typescript | 11/74 (14.9%) | 29/74 (39.2%) | 69/181 (38.1%) | 11/181 (6.1%) | 7/38 (18.4%) | 1/38 (2.6%) |

- Pooled dCW -16.97 pts, 90% interval [-19.60, -14.32].
- Pooled dFA (GM-461 Q5 shape: rank-1 positives refused, languages weighted equally) -2.56 pts, 90% interval
  [-7.37, +2.05]; per language go -22.39, python -4.00, rust -8.16, typescript +24.32.
- 265 held-out NL verdicts differ between the arms (the A/B measures something).
- Kept right tops per shown-row language, F4 vs model: go 43 / 58, python 37 / 39, rust 40 / 44,
  typescript 63 / 45 (of 67 / 50 / 49 / 74).

## Observation for the owner (no decision taken)

The TypeScript threshold was matched to F4's FIT kept count (31 of 50 right tops, 62%). On held-out F4 keeps
63 of 74 TypeScript right tops (85%), while the model keeps 45 (61%), close to its FIT rate. F4's TypeScript
kept rate differs between the two halves, so the model refuses 18 more right TypeScript tops than F4 on
held-out. In exchange TypeScript CW pos falls 38.1% -> 6.1% and CW absent 18.4% -> 2.6%. Choosing a
TypeScript fallback or threshold from these numbers would use held-out to set a shipping parameter (Q3).

## Owner decision

"Новые TS-запросы до решения" (2026-12-22): Go, Python and Rust ship the
learned verdict; TypeScript keeps F4 until a fresh TypeScript query set
decides it. Choosing to keep TypeScript on today's verdict was made after
reading held-out; the Go/Python/Rust numbers above are unaffected by it.

## Fresh TS set (GM-788)

Question: does TypeScript pass the section 4 rule on a set it was never read on? Set: `eval/embedding/ts-fresh-gm788/`
(sha256 manifest verified: all files OK), 712 queries, all NL (every text has whitespace): excalidraw 417 positives /
102 absent, nest 150 / 38, task-tracker-mcp 3 / 2. The shipped constants are read from
`core-mcp/src/nl_verdict_model.rs` by `gm735_nl_verdict_measure.shipped_constants`; the stack stops unless it is jina /
l6 / K 30 / beta 20 and the CE sha256 matches. Read once.

Terms: "CW" in this document is confident-wrong, as in the held-out tables above: a positive whose shown top is wrong,
or an absent query, that the verdict lets through. Lower is better. Misled: a rank-1 positive the verdict refuses.

### Method

- Pipeline: the held-out read's, on the fresh set: `debug-embed-eval run` (int8-structured, fp32-r, int8, gte-small),
  the K=30 CE pairs (`gm700_rust_pairs.py dump`), Rust CE logits (ignored test `dump_logits_for_the_offline_eval`,
  debug test profile as in v2), import, then `gm461_learned_verdict` features and `arm_outs` (F4 at beta 20),
  `as_verdict` for the learned arm. Paired bootstrap, 10,000 resamples, seed 735.
- Driver (not in git): `.data/g-mesh/GM-788/s19/{pipeline.sh,measure.py,pairs.py}`, raw output `out.full.json`.
  It differs from `gm735_nl_verdict_measure.py` in: every query counts as unseen (no id-hash FIT/held-out split);
  no v2 parity fixture (it holds v2 rows only; z is the Python evaluation of the shipped constants, which matched the
  Rust fixture exactly on v2); per-corpus and per-kind strata.
- Deviations: the fp32 reference arm is `jina-v2-base-code-fp32-r` linked as `runs/jina-v2-base-code-fp32` (the loader
  uses that arm only for expected sets and manifest checks, never for the verdict); excalidraw and task-tracker-mcp
  use the v2 pinned checkouts (same shas); the release binary was rebuilt with `--features embed-eval`.
- Misled and CW indicators as `rerank_eval.gm434`. dCW (criterion 2) is `cw_indicator` over positives and absent
  queries; one language, so the equal language weighting is a no-op. Intervals: 95% = 2.5 / 97.5 percentiles; dCW
  also 90% (its 95th percentile is the one-sided 95% bound).
- Kind strata come from the target list's `stratum` (fn / type / other) of each positive; absent queries have none, so
  strata report misled and CW pos only.

### Result

Counts (F4 -> learned), delta in points with 95% interval:

| group | misled | CW pos | CW absent | dCW (pos + absent), 90% |
|---|---|---|---|---|
| pooled | 28/136 (20.6%) -> 95/136 (69.9%); **+49.26 [+39.71, +58.09]** | 305/570 (53.5%) -> 37/570 (6.5%); -47.02 [-51.23, -42.81] | 58/142 (40.8%) -> 2/142 (1.4%); -39.44 [-47.89, -31.69] | -45.51 [-48.60, -42.42] |
| excalidraw | 27/103 (26.2%) -> 78/103 (75.7%); +49.51 [+38.83, +60.19] | 212/417 (50.8%) -> 22/417 (5.3%); -45.56 [-50.36, -40.77] | 41/102 (40.2%) -> 1/102 (1.0%); -39.22 [-49.02, -30.39] | -44.32 [-47.78, -40.66] |
| nest | 1/30 (3.3%) -> 16/30 (53.3%); **+50.00 [+33.33, +66.67]** | 93/150 (62.0%) -> 15/150 (10.0%); -52.00 [-60.00, -44.00] | 17/38 (44.7%) -> 1/38 (2.6%); -42.11 [-57.89, -26.32] | -50.00 [-55.85, -44.15] |

task-tracker-mcp (3 positives, 2 absent) is in pooled only: misled 0/3 -> 1/3.

Per kind stratum (positives; pooled, then nest alone):

| stratum | n rank-1 positives | misled F4 -> learned, delta [95%] | CW pos F4 -> learned, delta [95%] |
|---|---|---|---|
| function, pooled (503) | 116 | 24.1% -> 75.0%; +50.86 [+40.52, +61.21] | 54.1% -> 6.6%; -47.51 [-52.09, -43.14] |
| type, pooled = nest (45) | 7 | 0/7 -> 3/7; +42.86 [+14.29, +85.71] | 62.2% -> 2.2%; -60.00 [-73.33, -46.67] |
| other, pooled (22) | 13 | 0/13 -> 5/13; +38.46 [+15.38, +69.23] | 22.7% -> 13.6%; -9.09 [-22.73, 0.00] |
| nest function (91) | 14 | 1/14 -> 9/14; +57.14 [+28.57, +78.57] | 67.0% -> 13.2%; -53.85 [-63.74, -43.96] |
| nest other (14) | 9 | 0/9 -> 4/9; +44.44 [+11.11, +77.78] | 28.6% -> 14.3%; -14.29 [-35.71, 0.00] |

Type and other rank-1 counts are small (7 and 13); read their intervals, not the points.

Kept right tops (rank-1 positives the verdict lets through): F4 108/136 (79%), learned 41/136 (30%); excalidraw 76 ->
25 of 103, nest 29 -> 14 of 30. Only 136 of 570 positives (24%) have a right top at all (v2 TS: about 46%), so the
misled denominators are small and the set is harder than v2 for retrieval. F4 keeps 79% of right tops, like v2
held-out (85%) and unlike the v2 FIT rate the threshold was matched to (62%); the learned verdict keeps 30%, far
below its FIT rate.

### Rule verdict (section 4, applied as written)

| criterion | pooled | excalidraw | nest |
|---|---|---|---|
| 2: dCW one-sided 95% upper bound < 0 | -42.42, **pass** | -40.66, pass | -44.15, pass |
| 3: misled delta point estimate <= +3 pts | +49.26, **fail** | +49.51, fail | +50.00, fail |

TypeScript fails criterion 3 on the fresh set, pooled and in each corpus. Nest, the types-rich corpus, agrees with
excalidraw: +50.00 points (interval above +33). Each stratum (function, type, other) is also above +3 with a lower
bound above 0. The earlier v2 result (+24.32 [+13.51, +36.49]) is reproduced in direction and larger here. Per the
design's Q3 the result goes to the owner; nothing was switched to F4 and no threshold changed.

### Control and machine state

- The arms differ: 403 of 712 NL verdicts differ between F4 and the learned verdict, so a null would have been
  visible. A never-refuse arm (threshold -inf through the same `as_verdict` path) gives 0 misled, against 28 for F4 and
  95 for the learned arm, so the misled count responds to the verdict.
- Machine: the machine was shared (load 134 at the build, 11 at the end). Steps (`time -p`, real / user / sys):
  build 1.02 / 0.35 / 0.39 (1 s here, rebuilt earlier in the dry run at 168 / 3.00 / 1.68); embeddings int8-structured
  excalidraw 233.54 / 651.72 / 2.74, nest 420.69 / 1126.59 / 5.18; fp32-r excalidraw 368.15 / 1082.64 / 5.56, nest
  532.74 / 1714.01 / 8.18; int8 excalidraw 104.06 / 400.25 / 1.80, nest 180.88 / 702.12 / 2.29; gte-small excalidraw
  39.09 / 149.29 / 0.69, nest 130.45 / 378.43 / 1.84; pair dump 15.16 / 5.03 / 0.97; Rust CE, 21,205 new pairs of 21,355
  (150 were cached from the dry run), 476.32 / 1567.91 / 5.88; import 2.38 / 2.06 / 0.31; measure 4.52 / 3.27 / 1.20.
  `uptime` at the end: load averages 10.86 28.85 32.73 (04:25). The task-tracker-mcp dry run ran the same stages at load
  44-134 (embeddings 9-27 s each, Rust CE 90.76 / 114.94 / 15.49 for 150 pairs).
