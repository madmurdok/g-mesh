# GM-761: why the CRE stack fails D6 (diagnosis result, FIT half only)

Design: `docs/design/GM-761-cre-d6-diagnosis.md`. Script: `eval/embedding/gm761_d6_diag.py` (seed 761, 10000 paired stratified resamples). Full tables (levels, every delta with 95% CI, sweep, folds): `docs/results/gm-761-diag-tables.md` (copy of the run's `diag.md`). TEST was not touched (control D1).

## Decision

**D-Fm (floors marginal) by the rule of design section 4; owner question Q3.** Not D-F, not D-M.

Numbers that decided it (arm F = CRE-ft l6, beta 40, CRE floors; deltas vs J40, points, FIT):

- Floors are feasible in every failing language: the in-sample floor sweep has a non-empty feasible set for go (0.35-0.51), rust (0.20-0.44), typescript (0.41-0.48); so D-M does not fire.
- D-F needs every failing cell to pass out-of-fold AND R1/R3 to pass. Out-of-fold (5 folds, rule 3.5 refit) F still fails **R3 +4.6** (bound +2.0) and **pooled R5 +2.3** (bound +2.0). The in-sample refit (go 0.46, python 0.50, rust 0.42, typescript 0.46) fixes pooled R5 (+1.4) but R3 stays **+5.0**.
- Floors do not fix R3: R3 is the name-query confident-wrong-positive rate; F is -2.2 [-5.1, +0.7] on NAME top-1 and +1.5 on NAME CW pos pooled, and the raised-floor arms (Fm, refit) keep R3 at +4.4 / +5.0. R3 also fails for Fq (+4.4) and passes for B (-1.8) and J20 (-1.6).

## Reading by language (arm F vs J40, FIT; interval in brackets)

| cell | top-1 | misled | CW pos | AUC_pos | rank term | verdict term |
|---|---|---|---|---|---|---|
| NL/go | +15.1 [+6.5, +23.8] | -31.9 [-45.3, -18.9] | -0.7 [-8.9, +7.5] | +16.4 [+3.8, +28.6] | -11.6 [-18.3, -5.1] | +10.9 [+4.8, +17.1] |
| NL/python | +11.4 [+5.4, +17.5] | +3.7 [-10.7, +18.0] | -16.0 [-23.2, -8.9] | +13.9 [+4.0, +23.8] | -4.3 [-6.8, -2.0] | -11.7 [-18.3, -5.2] |
| NL/rust | +14.8 [+9.5, +20.6] | -3.6 [-12.1, +3.8] | -14.8 [-21.6, -8.1] | +8.5 [-1.6, +18.5] | -12.3 [-17.3, -7.8] | -2.5 [-8.1, +2.9] |
| NL/typescript | +4.0 [-2.7, +10.7] | -3.6 [-17.3, +10.1] | -16.8 [-24.2, -9.3] | +15.9 [+5.5, +26.3] | -2.0 [-5.5, +1.4] | -14.8 [-21.9, -7.8] |
| NAME/go | -5.4 [-15.3, +4.2] | -3.1 [-9.7, +3.2] | +5.4 [-4.2, +15.5] | -4.5 [-25.9, +17.4] | +5.0 [-3.9, +14.1] | +0.4 [-3.2, +4.8] |
| NAME/rust | -1.3 [-6.9, +4.3] | +0.9 [-3.6, +5.4] | +0.6 [-5.4, +6.7] | +3.6 [-7.3, +15.1] | +1.2 [-4.2, +6.6] | -0.6 [-2.9, +1.5] |
| NAME/typescript | +0.6 [-1.4, +3.0] | +0.7 [-2.2, +3.7] | -1.9 [-5.4, +1.3] | +3.1 [-8.7, +14.9] | -0.5 [-2.4, +1.1] | -1.4 [-4.3, +1.1] |
| NAME/pooled | -2.2 [-5.1, +0.7] | -0.2 [-2.4, +2.0] | +1.5 [-1.5, +4.6] | +5.7 [-1.6, +13.2] | +2.0 [-0.6, +4.7] | -0.5 [-1.8, +0.8] |

(rank/verdict terms are the exact split of the CW-pos delta, identity D3 holds to 2e-16.) Ranking and separability of F are not worse than J40 on NL anywhere (top-1 up 4-15 points, AUC_pos up 8-16); NAME top-1 is flat to slightly down (go -5.4, python -6.8, CIs include 0 or touch it) and NAME AUCs are flat. So CRE-ft does not show a ranking or separability loss that would call for a model round (D-R, D-S not triggered); the NL CW-pos fall (-15 to -17 on python/rust/typescript) is a verdict effect of the lower CRE floors, as the prior in design section 0 said.

Forgetting (B vs F, base CRE with its own FIT-tuned beta 80 and floors): B is worse than F on NL top-1 in every language (go -15.1 [-22.4, -8.1], python -6.3, rust -8.9, typescript -8.7; all CIs exclude 0), and on NAME top-1 B is better only for go (+16.2 [+8.3, +25.0]) and rust (+11.5 [+5.7, +17.5]), with NAME AUC_abs +2.1 / +6.2. Feasible sets of B are non-empty in all languages. D-X (B beats F on top-1/AUC_pos in a failing language, with CI excluding 0) would apply to NAME go/rust, but only inside D-M, which did not fire.

FIT gates (pass = within bound), in-sample, point values:

| arm | R1 | R3 | R5 pooled | R2 go | R5 rust | R5 ts |
|---|---|---|---|---|---|---|
| J20 | +1.0 ok | -1.6 ok | -0.0 ok | -2.1 ok | -0.2 ok | -0.0 ok |
| F | -8.6 ok | +4.6 FAIL | +2.0 FAIL | -0.7 ok | +0.9 ok | +0.7 ok |
| Fq | -11.5 ok | +4.4 FAIL | +2.1 FAIL | -9.6 ok | +1.7 FAIL | +0.8 ok |
| B | -16.0 ok | -1.8 ok | +1.3 ok | -21.2 ok | -1.2 ok | +0.6 ok |
| Fm | -6.8 ok | +4.4 FAIL | +1.3 ok | -10.3 ok | -0.8 ok | +0.7 ok |
| F refit in-sample | -10.0 ok | +5.0 FAIL | +1.4 ok | -13.0 ok | -0.8 ok | -0.0 ok |
| F out-of-fold | -9.1 ok | +4.6 FAIL | +2.3 FAIL | -13.7 ok | -0.8 ok | +0.7 ok |

Caveats for the owner (Q3): (1) On FIT the TEST failures at R2 go and R5 rust/typescript do not reproduce for F in-sample (they pass); the FIT failures are R3 and pooled R5. (2) The feasibility sweep scores only per-language dR2/dR5, so it cannot see R3; the R3 failure persists under every floor choice tried, so branch 2 alone is unlikely to pass R3 on TEST. (3) The base-CRE arm B passes R3 and pooled R5 in-sample but fails them out-of-fold (+3.3, ts R5 +1.3), so B is not a clean fix either. Rule 3.5 refit on all of FIT (not adopted, `floors_refit.json` not committed since D-F did not fire): go 0.46, python 0.50, rust 0.42, typescript 0.46.

## Controls (all pass)

D1 TEST guard (planted held-out row raises); D2 per-query flags equal `gm461.per_query_rows` (0 differ, all arms); D3 split identity, max |diff| 1.9e-16; D4 `name_fit(F)` = `CRE_FLOORS` of `variant.rs` = 0.38/0.50/0.44/0.48 (go 0.38 is a fitted value equal to the default); D5 J40 self-refit dR5 = 0 in every language; D6 arms differ (shown top differs F vs J40 843, B vs F 692, Fq vs F 556); D7 shuffled-label AUC_pos 0.503 [0.467, 0.538] covers 0.5; gm452 run agrees (max diff 0, 120 cells). Must-confirm C2/C3: setup accepted the base CRE run with the new cache and all arms loaded with no KeyError, 1748 FIT rows each, 0 dropped; C4 above.

## Base CRE Rust scoring (cache `rerank_cache_gm761`, clone of `rerank_cache_gm700_rust`)

102924 pairs over 3431 queries scored by the ignored test `dump_logits_for_the_offline_eval` (debug profile, `G_MESH_RERANK_MODEL_DIR` = the quint8 l6 model whose sha256 matches the pinned `c80a8b34...`). Agreement vs cached Python quint8 on the 42012 overlapping pairs: mean |d| 0.0062, max 0.32, top-10 set differs on 70 of 3396 queries.

## Machine state and wall time

Launch 18:06, end 19:33 (script 5233 s). Load average at start 265 / 345 / 376, falling to 8.4 / 47.9 / 150 at the end (other sessions; 200-680 during scoring). Build of the debug test binary: real 380 s, user 414 s (target cloned from `gm745`). Scoring 102924 pairs: ~4860 s in 10 chunks (275-1056 s each, load-dependent). Diagnosis script: `real 303.30 user 286.39 sys 17.38` (setup 13-21 s per arm, sweep+refit 78 s, bootstrap 299 s). Two earlier launches stopped on script bugs (model dir not set, `wc -l` padding) before any result was produced.
