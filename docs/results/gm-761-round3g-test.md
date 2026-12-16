# GM-761 round 3, fallback G: held-out TEST (run once)

Verdict: **PASS.** Every R1-R3 and R5 bound holds on the held-out half, for both the l6 (beta 80) and the qat (beta 10) stacks, against jina l6 beta 40 with shipped floors. D9 (GM-737 G-A report vs jina int8) passes Q1-Q5. The FIT G2 check vs F was waived by the owner ("Финальный тест G (Recommended)": F is not shipped); FIT had G2/pooled and G2/typescript failing (see gm-761-round3g-fit-gate.md). One run, nothing changed after seeing a number.

## Inputs

All under `~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data/gm761/measure-r3g/` (`D`).

| item | value |
|---|---|
| candidate | `D/quant/q1b/coderankembed-int8-sq-s7/model.onnx`, sha256 `f9ca7aee9eb64da32ee8a10d475d348c4622e3722de4a76e0ab107b1a8490329`, alpha 0.8 |
| v2 arm | `gm761-cre3g-int8sq-structured`; caches `rerank_cache_gm761r3g_l6`, `rerank_cache_gm761r3g_qat` |
| floors | `D/gate/floors_refit_N.json` = `floors_refit_Nq.json`, sha256 `7510fa534de55dbcca60a01079431c674fa42d8902eb957063ddba2b1b2950a6`: go 0.42, python 0.51, rust 0.45, typescript 0.45 |
| l6 beta (N) | 80 (`D/gate/beta_N.json`, sha256 `cf99a5a5...5712a7`) |
| qat beta (Nq) | 10 (`D/gate/beta_Nq.json`, sha256 `d4bfdd28...b3476`) |
| base | jina, l6 beta 40, shipped floors, cache `rerank_cache_gm700_rust` |
| script | `D/test/test.sh` (sha256 `8f569afd86e94be9...`), logs and per-query JSONL in `D/test/`, summary `D/test/summary.txt` |

Commands: `gm461_learned_verdict.py --work <v2 work> --cache-dir <cache> --ce <l6|qat> --st-runs runs/gm761-cre3g-int8sq-structured --floors-json <floors> --beta <beta> --per-query-out pq_*.jsonl` (base: no `--st-runs`/`--floors-json`, `--beta 40`), then `gm452_paired_bootstrap.py --base-stack pq_jina_b40.jsonl --stack pq_cre_*.jsonl --base-arm F4 --stack-arm F4 --seed 759 --resamples 10000`. The base per-query file was regenerated (the GM-759 scratch copy no longer exists). Delta = candidate minus base, points; positive CW / misled is worse. There is no test stage in `run_measure.sh`; `test.sh` is the one background script.

## R1-R5 (point [95% CI])

Bounds: R1 NL pooled CW pos upper <= +2.0; R2 NL CW pos per language point <= +3.0; R3 name pooled CW pos upper <= +2.0; R5 name misled per language point <= +1.0 and pooled upper <= +2.0; R4 is not a control (floors change).

| rule | l6 beta 80 | qat beta 10 | pass |
|---|---|---|---|
| R1 NL pooled CW pos | -14.4 [-18.3, -10.6] | -16.7 [-20.7, -12.9] | yes / yes |
| R2 NL CW pos go / python / rust / typescript | -5.4 / -23.2 / -21.1 / -9.9 | -8.2 / -25.8 / -23.0 / -12.2 | yes / yes |
| R3 name pooled CW pos | -9.8 [-13.2, -6.4] | -11.7 [-15.2, -8.1] | yes / yes |
| R5 name misled go / python / rust / typescript | -3.2 / -0.5 / -1.6 / -0.0 | -3.2 / -0.7 / -1.5 / -0.0 | yes / yes |
| R5 name pooled misled | -1.1 [-3.1, +0.8] | -1.1 [-3.2, +0.8] | yes / yes |

Per language CIs (CW pos NL, l6): go [-12.9, +2.1], python [-31.3, -15.2], rust [-30.0, -12.0], typescript [-16.9, -3.3]; qat: go [-15.9, -0.5], python [-34.0, -17.9], rust [-32.1, -13.5], typescript [-18.8, -5.8]. Name misled CIs, l6: go [-8.2, 0.0], python [-6.3, +5.6], rust [-6.1, +2.4], typescript [-2.5, +2.4]; qat: go [-8.2, 0.0], python [-6.5, +5.2], rust [-6.1, +2.5], typescript [-2.5, +2.4].

Outside the rules, for the record (l6 / qat): NL misled pooled -2.7 [-8.5, +3.1] / -1.3 [-7.1, +4.7], but per language python +18.9 [+3.9, +34.3] / +18.9 [+4.1, +33.7] and typescript +9.7 [+0.2, +19.3] / +10.1 [-0.3, +20.2] (go -24.0, rust -13.3 / -10.9); NL CW absent pooled -3.7 [-11.4, +4.1] both, python -20.0, go +12.2 [0.0, +24.4]; name CW absent pooled -13.9 [-17.8, -10.1] both. No NL misled rule is part of R1-R5; the python NL misled rise is a finding for the owner.

## D9: GM-737 G-A report vs jina int8 (all of v2)

`D/test/report-ga.json`. Verdict: `Undecided("quality gates pass; costs (D11) not measured")`; winner: none, keep jina (costs not measured, as in GM-737).

| gate | result | detail |
|---|---|---|
| Q1 | pass | recall@10 lower bound +13.6 pts > 0 (candidate 0.766 [0.747, 0.785] vs jina 0.608) |
| Q2 | pass | MRR lower bound +0.151 > 0 (0.548 vs 0.380) |
| Q3 | pass | worst language typescript +9.7 pts (>= -10) |
| Q4 | pass | confident-wrong delta -21.4 pts, upper -18.0 (<= +5) |
| Q5 | pass | false-alarm delta -1.2 pts, upper +1.9; by language go -2.7, python +0.0, rust +0.0, typescript -1.9; own rates go 0.0%, python 8.7%, rust 15.3%, typescript 6.1% |

Controls and floor parity pass; random r@10 0.010, shuffled 0.011.

## Timing (`/usr/bin/time -p`, 8-CPU shared machine, load 5-22 at step starts)

| step | real s | user s | sys s |
|---|---|---|---|
| jina b40 per-query | 36.97 | 28.95 | 11.05 |
| CRE l6 per-query | 34.81 | 28.51 | 9.58 |
| CRE qat per-query | 44.06 | 35.02 | 12.14 |
| bootstrap l6 | 6.31 | 6.10 | 0.31 |
| bootstrap qat | 5.97 | 5.90 | 0.28 |
| G-A report | 1.40 | 0.88 | 0.12 |

CPU-bound (user close to real), not waiting.
