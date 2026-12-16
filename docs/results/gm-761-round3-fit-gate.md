# GM-761 round 3: soup build and FIT gate

Measure slice S58. FIT half only; TEST untouched. Data root `~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data` (D below). Out dir `D/gm761/measure-r3`.

## Verdict

Gate exit 1: "fail: report, owner question" (decision D-Fm, floors marginal). Failing items: G2/pooled, G2/rust (fallback trigger per owner Q2), plus G1 R2/typescript in-sample for N and Nq. No GPU job launched.

## Arms and paths

- F = `D/gpu-runs/gm737-cre-final-9abed6e5ca11-20261202T2255`
- N (round-2 final) = `D/gpu-runs/gm761-cre2-final-4bdee625bcb4-20261215T0450-w2`
- Soup run (lam 0.8) = `D/gm761/measure-r3/soup-run`; C-M (onnx max cos dist 1.1e-12) and S-lam (torch 0.567956 = ORT 0.567956) pass.
- Candidate int8 (alpha 0.8, Q1b): `D/gm761/measure-r3/quant/q1b/coderankembed-int8-sq-s7` (recipe.json step q1b; alpha-0.7 Q1 candidate kept at `quant/q1/...`, recipe-q1.json)
- Shuffled int8 (alpha 0.8): `D/gm761/measure-r3/quant/shuffled/coderankembed-int8-sq-s7`
- v2 arms `gm761-cre3-int8sq-structured`, `gm761-cre3-shuf-int8sq-structured`; CE caches `rerank_cache_gm761r3_{l6,qat,shuf_l6}`.
- Gate outputs: `gate/round_gate.json`, `gate/diag.md`, `gate/diag.json`.

## Rule S-lam (dev only)

Thresholds: NL dev MRR >= 0.56367, name MRR > 0.7360 (C-Fn).

| lam | NL dev MRR | name dev MRR | eligible |
|---|---|---|---|
| 0.5 | 0.57035 | 0.8111 | yes |
| 0.6 | 0.57205 | 0.8238 | yes |
| 0.7 | 0.57121 | 0.8383 | yes |
| 0.8 | 0.56796 | 0.8496 | yes |

Chosen lam = 0.8 (largest eligible). Lam-0.5 reproduces probe P1 (0.57035 +- 0.0005).

## Quant

Q1: alpha 0.7 best of sweep; gate median 0.99498, p1 0.98563, 139,242,905 B; C-P2 int8 0.56326 >= floor 0.55166. Best alpha on the edge, so Q1b was run by hand as in round 2: sweep 0.8/0.9, best 0.8 (median 0.99602 vs 0.99572 at 0.7). Q1b gated: median 0.99546, p1 0.98778, same size; C-P2 int8 0.56135 >= floor 0.55166: pass. No QAT (refused on a soup).

## Gates (FIT, m = 1.5 points, seed 761, 10,000 resamples)

- G0 (D1-D7, gm452 agreement, D6 N vs F, Nq vs N, C-M, S-lam): all pass.
- G1 (N and Nq, in-sample refit and OOF; bounds R1/R3/R5 pooled 0.02, R2 0.03, R5 per language 0.01): all pass except R2/typescript in-sample: N +6.04 pts, Nq +3.36 pts (bound 3.0). OOF R5 pooled: N +0.11 pts, Nq +0.38 pts (bound 2.0). OOF R2/typescript: N -10.7, Nq -8.1 (pass).
- G2 (N vs F, NL r@10, bound lo > -1.0 pooled, point > -2.0 per language): FAIL. pooled -1.7 [-3.4, 0.0]; go -1.4 [-4.7, +1.9] ok; python -1.1 [-4.4, +1.8] ok; rust -4.1 [-8.1, -0.6] FAIL; typescript 0.0 [-3.3, +3.3] ok.
- G3 (N vs F, name top-1): pass. go +13.5 pts, CI lo 6.33 vs bar 8.11 (point 13.51); rust +12.1 pts, CI lo 6.21 vs bar 5.73 (point 12.10). Pooled names top-1 +8.7 [+6.0, +11.6].
- G4 (S vs B): pass; NL lo -1.89, NAME lo -3.44 (pooled top-1 NL -0.3 [-1.9, +1.3], NAME -2.0 [-3.4, -0.6]).
- Clamped targets (floors_refit at m = 1.5): none for N or Nq, in-sample or any of the 5 folds (all false). Refit floors N: go 0.46, python 0.51, rust 0.48, typescript 0.40 (D5 at m = 0: 0.58/0.59/0.57/0.55, dR5 all 0).
- Decision string: "D-Fm: floors marginal (owner question Q3)".

## Timing (laptop; uptime load at start)

soup real 4206 s (load 14.8); quant 3222 s (load ~119); Q1b by hand 2327 s (load 127); runs 4927 s (load 223); ce 1278 s (load 165); gate 477 s (load 33). user/sys in the stage logs `D/gm761/measure-r3/summary.txt` and scratchpad r3_*.out.

## Trigger

G2 failed (pooled and rust): the fallback G runs (owner Q2). Orchestrator dispatches the fallback slices.
