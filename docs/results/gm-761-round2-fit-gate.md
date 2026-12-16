# GM-761 round 2: FIT gate (S47)

TEST was not touched. No code changed.

## Verdict

Gate exit code 1: **FIT gate fails** (report, owner question; no TEST run). The `gate` stage script itself exits 0 for exit 1/3; the code above is gm761_d6_diag.py's, recorded in `round_gate.json`.
Decision branch of the diag: `D-Fm: floors marginal (owner question Q3)`.
Controls D1-D7 and gm452_run_agrees all pass (no stopped control). G3 (name recovery) passes, so owner rule O2 (stop if G3 fails) was not triggered.

Failing gates: G1 OOF R5 (N and Nq, pooled and python), G2 (pooled and all four languages).

## Arms and runs (FIT half, seed 761, 10,000 resamples)

- Final run: `gpu-runs/gm761-cre2-final-4bdee625bcb4-20261215T0450-w2`.
- Candidate int8 (arm N = l6 CE beta 40, Nq = qat CE beta 5): `gm761-cre2-int8sq-structured`, alpha 0.8, from `measure/quant/q1b/coderankembed-int8-sq-s7` via `quant/recipe.json` (step q1b, "R1 s7"). The superseded q1 alpha-0.7 dir was not used.
- Shuffled control (S, l6, beta 160): `gm761-cre2-shuf-int8sq-structured`, alpha 0.8, `quant/shuffled/coderankembed-int8-sq-s7`.
- Reference arms: J40/J20 jina-v2-base-code int8, F = gm737-cre-full int8 (Fq qat), B = coderankembed int8, Fm.
- No QAT training ran. The `ce` stage's "qat" arm is the QAT cross-encoder cache (clone of rerank_cache_gm741_qat), not an embedding QAT artifact; `runs` and `gate` need none. Nothing unclear.
- Floors (refit): N go .48 / python .52 / rust .49 / ts .50, Nq .49/.54/.49/.51.

## Gates

G0: D1-D7, gm452_run_agrees, D6 (N vs F, Nq vs N): all pass.

G1 (candidate minus J40, in dR points as fractions; bound is the max allowed rise):

| cell | N in-sample | N OOF | Nq in-sample | Nq OOF | bound |
|---|---|---|---|---|---|
| R1 | -0.112 ok | -0.112 ok | -0.142 ok | -0.137 ok | 0.02 |
| R3 | -0.041 ok | -0.041 ok | -0.040 ok | -0.040 ok | 0.02 |
| R5 pooled | 0.0145 ok | **0.0244 FAIL** | 0.0163 ok | **0.0219 FAIL** | 0.02 |
| R5 go | -0.019 | -0.004 | -0.004 | -0.004 | 0.01 |
| R5 python | -0.002 | **0.0114 FAIL** | -0.002 | **0.0122 FAIL** | 0.01 |
| R5 rust | -0.012 | -0.005 | -0.012 | -0.005 | 0.01 |
| R5 typescript | -0.001 | 0.0058 | -0.0004 | -0.0004 | 0.01 |
| R2 go/py/rust/ts | all negative, ok | all negative, ok | all negative, ok | all negative, ok | 0.03 |

G2 (NL r@10, N vs F; bound pooled LB >= -1 pt, per language point >= -2 pt): all FAIL.
- pooled -3.8 [-5.7, -1.8] (LB -5.7 < -1)
- go -4.1 [-8.5, 0.0]
- python -2.3 [-6.2, +1.2]
- rust -5.9 [-10.1, -2.3]
- typescript -2.7 [-6.5, +0.7]

G3 (NAME top-1, N vs F; LB > 0 and point >= half of base-F bar): pass.
- go +13.5 [+6.1, +21.7]; bar 8.1
- rust +14.0 [+7.5, +20.6]; bar 5.7
- Others: python +12.2 [+5.2, +20.3], typescript +2.6 [+0.6, +5.5], pooled +9.8 [+6.9, +12.9].

G4 (shuffled S vs B): pass.
- NL pooled LB -0.78 pt (r@10 -0.3 [-1.7, +1.1])
- NAME pooled LB -3.0 pt (top-1 -1.7 [-3.0, -0.7])
- No gain from the shuffled arm.

N vs J40 (OOF), NL r@10: pooled +10.5 [+7.2, +13.7]; NAME top-1 pooled +7.6 [+4.7, +10.7].

Full tables: `~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data/gm761/measure/gate/{round_gate.json,diag.md,diag.json}`.

## Stages (machine state)

| stage | uptime load avg (1/5/15) at start | `time -p` real / user / sys (s) |
|---|---|---|
| release build (g-mesh, embed-eval; needed because the worktree had no binary) | not recorded | not recorded |
| runs (12 embedding runs) | 6.08 / 7.95 / 7.68 | 1528.73 / 5826.84 / 41.19 |
| ce (3 caches, 22281 / 26719 / 4436 new pairs) | 7.54 / 8.00 / 10.86 | 901.02 / 3203.18 / 33.91 |
| gate | not recorded separately; summary end load 4.64 / 6.77 / 8.95 | 235.96 / 353.91 / 53.79 |

The first `runs` attempt failed immediately: no `target/release/g-mesh` in the worktree. The binary was built with the header's command (`cargo build --release -p g-mesh --features embed-eval`) and `runs` was rerun with identical settings.
