# GM-761 round 3, fallback G: cre3-final FIT gate

Measure slice S68. FIT half only; TEST untouched. Data root `~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data` (D below). Out dir `D/gm761/measure-r3g`.

## Verdict

Gate exit 1: "fail: report, owner question" (decision string "D-Fm: floors marginal (owner question Q3)"). Failing items: G2/pooled and G2/typescript. G0, G1, G3 and G4 pass. TEST is not run: the FIT gate did not pass.

## Arms and paths

- GPU run (final + shuffled steps, full-lr1e-5-names, epoch 1, g5.2xlarge spot, us-west-2): `D/gpu-runs/gm761-cre3-final-304a09e70618-20261215T1829`.
- F = `D/gpu-runs/gm737-cre-final-9abed6e5ca11-20261202T2255`; round-2 N = `D/gpu-runs/gm761-cre2-final-4bdee625bcb4-20261215T0450-w2`.
- Candidate int8 (alpha 0.8, Q1b): `D/gm761/measure-r3g/quant/q1b/coderankembed-int8-sq-s7` (recipe.json step q1b; alpha-0.7 Q1 candidate kept at `quant/q1/...`).
- Shuffled int8 (alpha 0.8): `D/gm761/measure-r3g/quant/shuffled/coderankembed-int8-sq-s7`.
- v2 arms `gm761-cre3g-int8sq-structured`, `gm761-cre3g-shuf-int8sq-structured`; CE caches `rerank_cache_gm761r3g_{l6,qat,shuf_l6}`.
- Gate outputs: `D/gm761/measure-r3g/gate/{round_gate.json,diag.md,diag.json}`.

## Dev reproduce (before quant)

PASS. Epoch-1 dev of the final run: NL MRR 0.56747 vs grid 0.56747 (diff 0.00000, tol 0.003); names 0.85653 vs 0.85653 (diff 0.00000, tol 0.010).

## Quant

Q1: alpha 0.7 best of sweep (edge); gate median 0.99554, p1 0.98605, 139,242,905 B; C-P2 int8 0.56582 >= floor 0.55120. Q1b run by hand as in rounds 2 and 3: sweep 0.8/0.9, best 0.8 (median 0.99618 vs 0.99585 at 0.7). Q1b gated: median 0.99590, p1 0.98769, same size; C-P2 int8 0.56059 >= floor 0.55120: pass, so alpha 0.8 is the candidate. No QAT (GM-737 rule not triggered; Q1 passed).

## Gates (FIT, m = 1.5 points, seed 761, 10,000 resamples)

- G0 (D1-D7, gm452 agreement, D6 N vs F, Nq vs N): all pass.
- G1 (N and Nq, in-sample refit and OOF; bounds R1/R3/R5 pooled 0.02, R2 0.03, R5 per language 0.01): all pass. In-sample R5 pooled N +0.05 pts, Nq +0.03 pts. OOF R5 pooled (R5 OOF): N +0.82 pts, Nq +0.79 pts (bound 2.0); OOF R5 per language within bound for every language (python -1.5, typescript -1.4, rust -1.2 pts reported as signed values, all ok per the gate).
- G2 (N vs F, NL r@10, bound lo > -1.0 pooled, point > -2.0 per language): FAIL. pooled -1.3 [-2.5, 0.0] (lo -2.53 < -1.0) FAIL; go -0.7 ok; python -1.1 ok; rust -0.6 ok; typescript -2.7 [-5.6, -0.6] FAIL (point < -2.0).
- G3 (N vs F, name top-1): pass. go +12.2 pts, CI lo 5.26 vs bar 8.11 (point 12.16); rust +13.4 pts, CI lo 7.10 vs bar 5.73 (point 13.38). Pooled names top-1 +8.3 [+5.6, +11.1].
- G4 (S vs B): pass (NL lo -0.167, NAME lo -0.171 as read by the gate).
- Clamped targets (floors_refit at m = 1.5): none for N or Nq, in-sample or any of the 5 folds.
- Decision string: "D-Fm: floors marginal (owner question Q3)".

## Spend

This job $1.8076 (1.591 instance-hours; first launch attempt in us-west-2 succeeded, no failed launches). GM-761 total $2.66 + $1.81 = $4.47 of the $8.00 cap ($9.50 hard); no QAT.

## Timing (laptop; uptime load at start)

quant real 1800.72 (load 3.8); Q1b by hand real 1657.06 (load 23.8); runs real 4964.86 (load 52.5); ce real 4165.64 (load 44.8); gate real 394.14 (load 59.8). Progress lines in `D/gm761/measure-r3g/progress.log`, summary in `summary.txt`.

## Decision rule

The FIT gate fails (G2 pooled and G2 typescript), so the next slice (TEST) does not run. The mechanical decision is "D-Fm: floors marginal", an owner question (Q3). Fallback G did not recover the NL r@10 regression against F that round 3's soup also showed (pooled -1.7 there, -1.3 here); names gain (G3) holds.
