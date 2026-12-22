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
