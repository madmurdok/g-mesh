# GM-802: refit prose verdict on jina + qat@5, held-out read

Design: `docs/design/GM-802-verdict-refit-qat.md` section 4. Commit measured: 05a31acd.
Script: `eval/embedding/gm735_nl_verdict_measure.py --work <v2 work> --ce qat --side heldout`
(paired bootstrap vs F4 at qat beta 5, 10,000 resamples, seed 735). Held-out read once (845 NL queries).
The model arm is the shipped verdict: a shown TypeScript row keeps F4.

## Verdict: criterion 3 FAILS on python

| criterion | result | pass |
|---|---|---|
| 2: pooled dCW go/python/rust, one-sided 95% upper < 0 | dCW **-18.87 pts**, 90% [-21.86, -16.01], upper **-16.01** | yes |
| 3 go: misled delta <= +3 | -5.95 pts, 95% [-17.86, +5.95] | yes |
| 3 python: misled delta <= +3 | **+4.76 pts**, 95% [-6.35, +15.87] | **no** |
| 3 rust: misled delta <= +3 | -13.46 pts, 95% [-23.08, -5.77] | yes |
| TypeScript (reported, not gated) | 0.00 (keeps F4), 95% [0, 0] | n/a |

Python misled: F4 18/63, model 21/63 (+3 queries). Not re-tuned; goes to the owner.

## qat vs l6 (different reranker stacks)

| | qat refit (jina+qat@5, this doc) | l6 (jina+l6@20, GM-735 results, held-out) |
|---|---|---|
| pooled dCW | -18.87 [-21.86, -16.01] (90%) | -16.97 [-19.60, -14.32] (90%) |
| upper 95% bound | -16.01 | -14.32 |
| misled go | -5.95 (26/84 vs F4 31/84) | -22.39 (9/67 vs 24/67) |
| misled python | +4.76 (21/63 vs 18/63) | -4.00 (11/50 vs 13/50) |
| misled rust | -13.46 (3/52 vs 10/52) | -8.16 (5/49 vs 9/49) |
| misled typescript | 0.00 shipped; +18.18 if model were on (reported) | +24.32 (model on, GM-735 shape) |

The l6 per-language CIs are not in the GM-735 results doc, so point estimates only. Query counts per
language differ between the two columns (qat run counts queries by shown-row language over the current
set: 84/63/52/88; GM-735 results: 67/50/49/74), so the columns are not paired and not strictly comparable.

Report-only, GM-735 shape (model on all four languages): pooled dCW over go/python/rust -19.36, upper -16.46;
the TypeScript misled delta would be +18.18 [+7.95, +28.41], which is why TypeScript stays on F4.

## Owner decision (2026-12-28)

First: "Python на правиле при QAT (Recommended)". The review (GM-802/S11) then re-ran the held-out read
once, deterministically, for the shipped verdict with Python on F4: pooled dCW go/python/rust -11.87, 90%
[-14.22, -9.57] (criterion 2 passes; misled go -5.95, python 0, rust -13.46), below l6's -16.97. With the
corrected numbers the owner chose: "Включить и для Python (Recommended)". The qat stack ships the refit
verdict for Go, Python and Rust (the shipped-arm numbers in the verdict table above, dCW -18.87);
`FLOOR_LANGUAGES` stays per stack and lists TypeScript on both. Python's criterion-3 miss (+4.76, 3 queries,
CI [-6.35, +15.87]) is accepted by that decision.

## Control: the arms differ

273 held-out NL verdicts differ between F4 and learned-qat (model on all four languages); 194 differ for
the shipped arm (TypeScript on F4). The A/B measures something.

## FIT checks (before held-out)

- qat FIT: kept right tops F4 = model per shown-row language (go 49, python 50, rust 56, typescript 44), misled
  delta 0.0 everywhere, fixture check 1652 rows, max |dz| 0.0, 0 verdict mismatches.
- l6 FIT re-run: kept go 39, python 46, rust 42, typescript 31, matching GM-735 (the model-arm FIT dCW over all
  four languages -17.38 [-19.93, -14.83] reproduced).

## Machine state

- Held-out run: `uptime` 12:00, load averages 164.61 236.79 205.79 (8 users); `time -p` real 30.52 user 17.00 sys 2.75.
  user is about 56% of real, so the process waited on a loaded machine; the output is deterministic
  (seed 735), the timings are not a result.
- qat FIT run: load 117.21 238.00 204.89; real 29.87 user 15.78 sys 2.83. l6 FIT re-run: real 26.54 user 16.17 sys 2.76.
