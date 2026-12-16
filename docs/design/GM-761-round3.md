# GM-761 round 3: weight interpolation of CRE-ft and the round-2 candidate (design)

Task: GM-761. Round 2: design `docs/design/GM-761-round2.md` ("r2 design N"),
FIT gate result `docs/results/gm-761-round2-fit-gate.md`, diagnosis
`docs/results/gm-761-cre-d6-diagnosis.md`. Line numbers are of this worktree at
`ccbacfa3`.

Owner decision this design starts from, verbatim: "Раунд 3 сейчас, внутри GM-761".

TEST was not touched. No training or GPU job ran. One CPU probe ran (section 1).

## 0. Summary

- **What failed in round 2.** Candidate N (LoRA r16 on base CRE, with name
  rows, epoch 1) recovers names (G3: go +13.5, rust +14.0 NAME top-1 vs F) but
  fails G2 (NL stack r@10 vs F: pooled -3.8 [-5.7, -1.8], every language below
  -2) and G1 out-of-fold R5 (pooled upper bound 2.44 (N) / 2.19 (Nq) vs 2.0;
  python point 1.14 / 1.22 vs 1.0).
- **Two different problems.** G2 is a model problem: N lost NL ranking that F
  had. G1-OOF R5 is mostly a floor-rule problem: it fails for **every** CRE arm
  measured, including the ones the round did not train (section 1, table 2: F 2.26, Fq 2.11, B 3.35, N 2.44, Nq 2.19 vs 2.0).
  No model choice is likely to pass it under the current rule.
- **Recipe (recommended): model soup.** theta(lam) = (1 - lam) * F + lam * N,
  elementwise over the 112 parameter tensors (same architecture, both start
  from base CRE). CPU only, $0 GPU. The probe: lam = 0.5 has **NL dev MRR
  0.5703**, above both F (0.5637) and N (0.5609), and **name dev MRR 0.8111**,
  at base level (0.8114) and above F (0.7360).
- **Selection (pre-registered, dev only):** grid lam in {0.5, 0.6, 0.7, 0.8};
  pick the largest lam whose NL dev MRR >= F's dev MRR (0.56367), with no
  band. FIT gates are run once, on the chosen lam only.
- **Floor rule (owner question Q1):** rule 3.5 with a misled margin m = 1.5
  points ("rule 3.5m"). m comes from the out-of-fold excess of the reference
  arms F, Fq and B, not from N or the soup. The R5 bound stays 2.0 / 1.0.
- **Fallback: one GPU final job** of the round-2 grid config that was never
  run to the end, `full-lr1e-5-names` epoch 1 (dev NL 0.5675, names 0.8565).
  It runs only if the soup fails G2 or G3. About $1.1-1.4, budget.py worst
  $3.94, inside the $5.34 left under the $8.00 cap.
- **Gates:** G0-G4 of r2 design 7, unchanged bounds, plus G0/C-M (the mixing
  path reproduces F at lam 0 and N at lam 1) and G4 on the shuffled controls
  mixed at the same lam.

## 1. Facts this design builds on

Table 1: round-2 numbers (from `gm761/measure/gate/round_gate.json`, `diag.json`, S46 notes).

| fact | value |
|---|---|
| dev, torch fp32 CPU (3,198 NL / 522 name queries) | base CRE NL 0.45697, names 0.8114 (C-0n); F NL 0.56367, names 0.7360 (C-Fn); N NL 0.56086, names 0.8783 |
| round-2 grid, epoch 1 (not run as a final) | `full-lr1e-5-names`: NL 0.5675, names 0.8565; epoch 2: 0.5634 / 0.8670 |
| round-2 selection | highest name MRR inside NL band 0.010 below F: picked LoRA (0.8783) over full (0.8565) |
| dev vs FIT | N is 0.0028 below F on NL dev MRR but -3.8 points on FIT NL r@10: a 0.010 band is far too wide for G2 |
| G3 margin of N | go +13.5 vs bar 8.1 (needs 60 % of N's gain), rust +14.0 vs bar 5.7 (41 %) |
| N vs J40 | NL r@10 +10.5 [+7.2, +13.7]; NAME top-1 +7.6 [+4.7, +10.7] |
| weights on disk | F: `gpu-runs/gm737-cre-final-9abed6e5ca11-20261202T2255/out/final/weights/model.safetensors`; N (merged): `gpu-runs/gm761-cre2-final-4bdee625bcb4-20261215T0450-w2/out/final/weights/model.safetensors` (paramsSha256 `d2486a38...`, export.json); both 546,938,144 B, the same 112 keys as base CRE's trainable state. Shuffled controls: the same runs' `out/shuffled/weights`. Grid runs saved no weights. |
| spend | gm761 ledger $2.6607 (grid 1.2755 + final 1.3852); cap $8.00, hard stop $9.50; left $5.34 / $6.84 |

Table 2: G1 R5 out-of-fold minus in-sample (points; same run, rule 3.5, 5 folds).

| arm | pooled (upper bound) | go | python | rust | typescript | R5 pooled OOF |
|---|---|---|---|---|---|---|
| F | +0.88 | +1.69 | +1.59 | 0.00 | +0.69 | 2.26 FAIL |
| Fq | +0.62 | 0.00 | +3.12 | 0.00 | 0.00 | 2.11 FAIL |
| B (base CRE) | +1.75 | +1.41 | +1.56 | +1.49 | +1.37 | 3.35 FAIL |
| N | +0.98 | +1.45 | +1.39 | +0.72 | +0.67 | 2.44 FAIL |
| Nq | +0.55 | 0.00 | +1.41 | +0.71 | 0.00 | 2.19 FAIL |

Rule 3.5 picks, per language, the **largest** floor whose in-sample misled
is <= J40's. In-sample the candidate therefore sits exactly at J40's misled
rate, with zero margin; on a held-out fold it lands above it. That excess is
1.4-1.6 points per language for most arms, close to the 1.0 per-language
bound. J40's floors are fixed, so J40 carries no such excess. The R5-OOF
failures are this structure, not a property of N.

Probe P1 (this slice, CPU, `scratchpad/r3probe/probe.sh`, script reuses
`train_encoder.dev_eval_all` exactly as the round-2 `pre` stage does for C-0n
and C-Fn):

| model | NL dev MRR | name dev MRR | name dev top-1 |
|---|---|---|---|
| F (C-Fn, round 2) | 0.56367 | 0.7360 | 0.6437 |
| N (round 2) | 0.56086 | 0.8783 | 0.7989 |
| **soup lam 0.5** | **0.57035** | **0.8111** | 0.7088 |
| F + (N - base) (task-vector sum) | 0.45452 | 0.6647 | 0.5556 |

- Delta norms from base: ||F - base|| = 3.02, ||N - base|| = 15.22, cosine
  between the two deltas 0.118. N moved five times further than F, almost
  orthogonally.
- The task-vector sum collapses (below base on both). It is dropped.
- The soup is above both endpoints on NL dev, the usual behaviour of
  interpolating two fine-tunes of one pretrained model.
- Machine: `uptime` load 18.9 at start, 52.5 at end (other sessions);
  `time -p` real 1380.6 / user 2663.0 / sys 244.3 s (6 threads, about 2
  cores effective). About 11 min per dev evaluation under that load.

## 2. Candidates

| option | what it does | cost | benefit | risk |
|---|---|---|---|---|
| **(i) soup F/N (Recommended)** | theta = (1-lam) F + lam N, lam from a dev grid; export, Q chain, FIT gates of one lam | $0 GPU; laptop ~2.5 h (section 5) | P1: lam 0.5 beats F on NL dev and is at base level on names; no training, no new hyperparameter beyond lam; F and N already passed their own shuffled controls | names are partly given back: on dev, lam 0.5 keeps 53 % of N's name gain, and FIT G3 go needs about 60 % (rust 41 %). Dev did not predict FIT for N (table 1). R3 of the soup lies between N (-4.0) and F (+4.6, FAIL); a soup close to F could fail R3 |
| (ii) regularised full FT with names (L2-SP to base, or KL to base on name windows) | new loss term and its strength | new loss code + grid of 2 strengths + final: ~$2.6-3.0, worst near $7; tests and verify slices | principled forgetting guard | nearly the whole remaining cap for one try; a new hyperparameter chosen on dev, which already misled once; base is only a partial name teacher (B fails R3/R5 out-of-fold) |
| (iii) LoRA from F on names (F + LoRA, NL rows kept, lower lr) | starts from F's NL, adds names in a low-rank delta | `--init-weights` for grid/final stages (today only `--stage qat`, `train_encoder.py:819-823, 1138-1154`), a grid: ~$2.5 | keeps F's NL by construction if lr is low | same unknown as (ii): the lr is picked on dev; new code path; the low-rank delta on F may not reach N's name gain |
| (iv) final run of `full-lr1e-5-names` epoch 1 ("G") | the round-2 grid point that was eligible but not picked | one final job ~$1.1-1.4 (budget worst $3.94); new route entry, no new training code | dev: NL 0.5675 (above F), names 0.8565 (above base): dominates F on both dev numbers | N was also fine on dev and failed FIT G2; a full FT may move name geometry again (names rows now present, so less likely) |
| (v) task-vector sum F + (N - base) | add both deltas | $0 | - | P1: collapses (NL 0.4545, names 0.6647). Dropped |

Chosen: **(i)**, fallback **(iv)**. (i) uses only existing weights, costs no
GPU, and the probe already shows a point that beats F on NL dev with names at
base level. (iv) is the cheapest GPU option whose dev numbers are known
before spending, and it needs no new training code. (ii) and (iii) both
spend most of the remaining cap on a new hyperparameter picked on dev, the
signal that misled round 2. They stay as owner options after round 3.

## 3. Selection rule (pre-registered)

**Chosen on dev, never on FIT gate numbers.** FIT then stays a pure gate, run
once on one candidate. The other way, choosing lam on FIT with an
out-of-fold check, was rejected for three reasons:

- every lam would need the full laptop chain (quant, v2 runs, CE scores:
  about 1.2 h each);
- the gate statistics would need nested folds over (lam, beta, floors);
- the one TEST run is the final guard, and an optimistic FIT choice spends
  that one shot at higher risk.

Rule S-lam (fixed by this note, before any soup FIT number exists):

1. Grid lam in {0.5, 0.6, 0.7, 0.8} (weight on N). 0.5 is re-measured by the
   slice's own script (P1's number is the reproduction check: within 0.0005).
2. For each lam: NL dev MRR and name dev MRR (torch fp32 CPU, the `pre`
   stage's `dev_eval_all(..., names=True)`).
3. Eligible: NL dev MRR >= F's dev MRR **0.56367** (C-Fn's `mrr`; **no
   band**: round 2 showed a 0.0028 dev loss became -3.8 points on FIT), and
   name dev MRR > C-Fn's 0.7360.
4. Pick the **largest eligible lam** (name gain rises with lam; G3 needs
   most of N's gain on go).
5. No eligible lam: stop the soup branch (report), go to the fallback.

The fallback G is not selected; it is fixed: config `full-lr1e-5-names`,
epoch 1 of the final run. That is the epoch whose grid dev numbers are
table 1's. The final run's own dev must reproduce them (NL within 0.003,
names within 0.010) or the run stops before quant (S1-style).

Forbidden, as in round 2: changing lam, beta, epoch, floors or the margin m
after a FIT number of the candidate is seen. beta and floors are fitted by
the unchanged rules (beta: `LV.tune_beta_on_fit`; floors: rule 3.5 or 3.5m,
whichever the owner picks in Q1).

## 4. Gates

Same as r2 design 7 (G0-G4, same bounds, R5 bound unchanged): arms N and Nq
are now the soup (or G) with the l6 and qat CEs; F, B, J40 are the references;
seed 761, 10,000 resamples; outcomes as r2 design 7 (all pass: TEST once; only
go cells: D-G; anything else: report, owner question).

Additions:

| id | gate | pass |
|---|---|---|
| G0/C-M (mixing control) | `soup.py mix` at lam 0 and lam 1 gives a state dict whose `params_sha256` equals F's `bestParamsSha256` (`14eb6aec...`, read from F's train.json) and N's export `paramsSha256` (`d2486a38...`, read from N's export.json); the fp32 ONNX exported from lam 0 matches F's `out/final/onnx-fp32` on 100 dev node texts (max cosine distance <= 1e-5) | all three hold; read back from files, never typed |
| G0/S-lam | the chosen lam's dev numbers in `soup_select.json` equal a re-evaluation of the exported fp32 ONNX by ORT (`ort_dev_eval`, NL within 0.002) | holds |
| G4 (soup form) | the shuffled controls mixed at the chosen lam, S(lam) = (1-lam) S_F + lam S_N, through the same Q chain, vs B: FIT stack top-1 lower bound <= 0 (NL and NAME) | as r2 G4 |
| G1 with rule 3.5m (only if Q1 = margin) | refit target = J40's misled minus m (m = 1.5 points) per language; in-sample and OOF views as before | bounds unchanged |

Notes:

- If the two shuffled controls stopped at epoch 0, S(lam) is base CRE. G4
  is then a check of the mixing and export path, not of learning. The
  slice records whether S_F and S_N equal base (params sha vs base's).
  F's and N's own shuffled controls already passed (GM-737 S5, round-2 G4).
- **Margin m (Q1).** m = 1.5 points is the median of the non-zero
  per-language out-of-fold excess of the reference arms F, Fq and B in
  table 2 (0.69, 1.37, 1.41, 1.49, 1.56, 1.59, 1.69, 3.12 -> median
  1.525, rounded to 1.5). The candidate arms N/Nq are not used. With m the
  floors are lower: fewer right answers are refused, and a few more wrong
  answers are shown with confidence. N's out-of-fold headroom on those
  gates is wide (R2 -8.6 to -21.9 vs bound +3; R3 -4.1 vs +2); the soup's
  is unknown, especially R3 (F was +4.6).
- **D5 runs with m = 0.** D5 (J40 refit against itself gives dR5 = 0) is a
  control of the rule's code; with a margin it would be negative by
  design.
- **Ship path.** If TEST passes, the shipped `CRE_FLOORS` come from the same
  rule (3.5m if chosen) on all of FIT, as r2 design 9.

## 5. GPU plan and laptop time

Soup branch: **$0 GPU.** Laptop, at the round-2 stage times:

| stage | estimate |
|---|---|
| dev grid, 4 lam (+ 0.5 repro) | 4 x 6-11 min = 25-45 min |
| mix chosen lam + shuffled mix, fp32 export, C-P, C-M | ~15 min |
| quant (Q1 sweep, Q1b if 0.7 or 0.8 wins as round 2 did, gate, C-P2; shuffled int8) | 20-40 min (round 2: Q1 1185 s, Q1b 701 s) |
| runs (2 arms x 6 corpora) | ~25 min (round 2: 1529 s) |
| ce (3 caches, new pairs only) | ~15 min (round 2: 901 s) |
| gate | ~4 min (round 2: 236 s) |
| **total** | **~2-2.5 h** |

Fallback G (only if the soup fails G2 or G3, or no lam is eligible): one
`cre3-final` job (final + shuffled), g5.2xlarge spot. Estimate: GM-737's
full final (80.9 min) with x1.194 steps for name rows = ~90 min. At round
2's pulled rate ($1.3852 / 1.832 h = $0.756/h) up to GM-737's ($0.92/h),
that is **$1.1-1.4**. budget.py worst case (230 + 27) / 60 x 0.92 = **$3.94**.
$2.66 + $3.94 = $6.60 <= $8.00. QAT only by the GM-737 rule, checked
against the pulled spend at launch (~$4.0 + $1.78 = $5.8 <= $8.00).
Nothing runs past the $9.50 hard stop. December month rule ($45): unchanged
by the soup.

## 6. Edit map (code slices)

Training/laptop side (code slice T):

| file:lines | function | change |
|---|---|---|
| `eval/training/gm761/soup.py` | new | subcommands: `dev --lams 0.5,0.6,0.7,0.8 --out soup_dev.json` (load base via `TE.load_model("cre", a, dev)`, read F and N state dicts, check params sha256 against F's train.json `bestParamsSha256` and N's export.json `weights.paramsSha256`, mix, `L.load_trainable`, `TE.dev_eval_all(..., names=True)`); `select soup_dev.json --f-mrr <C-Fn mrr> --f-name-mrr <C-Fn nameMrr>` (rule S-lam, writes `soup_select.json`, exit 2 if none eligible); `mix --lam L --out <run dir>` (writes a pseudo-run `out/final/{weights/model.safetensors, onnx-fp32/, export.json}` and `out/shuffled/...` from the two shuffled weights, the layout `gm737/run_measure.sh quant` reads at `:415, 419-421, 516`; export.json carries `cp` from `X.parity_embed` and `weights` from `save_weights`); `cm` (G0/C-M, writes `cm.json`) |
| `eval/training/gm730/train_encoder.py:164-173` | `load_model` | unchanged; reused |
| `:229` | `Data` | unchanged; reused (`--names-dir`) |
| `:522` | `dev_eval_all` | unchanged; reused |
| `:600-612` | `save_weights` | unchanged; reused for the soup's weights |
| `:615` | `write_cre_export_json` | unchanged; reused with extra `{"soup": {"lam", "F", "N"}}` |
| `eval/training/gm730/trainlib.py:265-279, 324-330` | `trainable_state`, `load_trainable`, `params_sha256` | unchanged; reused |
| `eval/training/gm730/export.py:173, 400` | `export_dir`, `parity_embed` | unchanged; reused |
| `eval/training/gm761/run_measure.sh:84-85, 69-100` | constants | `ROUND` (default `r2`, so round 2 replays unchanged). `ROUND=r3` sets `OUT=$GM761_DATA/measure-r3`, `CAND=gm761-cre3-int8sq-structured`, `SHUF=gm761-cre3-shuf-int8sq-structured`, caches `rerank_cache_gm761r3_{l6,qat,shuf_l6}` |
| `:262-265` (new block after `pre`) | stage `soup` | `soup.py dev`, `select`, `mix` into `$OUT/soup-run`, `cm`; copies round 2's `measure/s0.json` into `$OUT` (quant needs a passing s0; the file is the base-model laptop check, still valid) and records its sha256; one summary line per step |
| `:288-297` | stage `quant` | unchanged; called with `--run $OUT/soup-run` |
| `:300-327` | stage `runs` | unchanged apart from the `ROUND` names |
| `:329-377` | stage `ce` | cache names from `ROUND` (`:372-374`) |
| `:380-397` | stage `gate` | passes `--cand-l6-cache-dir`, `--cand-qat-cache-dir`, `--shuf-l6-cache-dir` for r3, `--misled-margin $M` (Q1), `--cm-json $OUT/cm.json` |

Eval side (code slice E):

| file:lines | function | change |
|---|---|---|
| `eval/embedding/gm761_d6_diag.py:431-451` | `refit` | `margin=0.0` parameter: target = J40 misled - margin |
| `:465-478` | `oof` | pass `margin` through |
| `:824` | D5 self refit | stays at margin 0 |
| `:850-851` | refit loop | `refit(pp, arm.floors, margin=a.misled_margin)`, `oof(..., margin=...)` for every arm in `REFIT_ARMS` (the reference views use the same rule, so they can be compared) |
| `:572-619` | `round_gates` | `G0/C-M` and `G0/S-lam` read from `--cm-json` (missing file = failed gate); records `misledMargin` in `round_gate.json` |
| `:690-733` | `parse_args` | `--misled-margin` (float, default 0), `--cm-json` |
| `:895-898` | outputs | `floors_refit_N.json` written with the margin in force (these are the ship floors) |

Fallback G (code slice T2, only if needed):

| file:lines | function | change |
|---|---|---|
| `eval/training/gm730/make_jobs.py:97-124` | routes | `cre3` = `COMMON["cre2"]` (names, `--select name` replaced by a fixed epoch: `--select fixed --epoch 1` if `train_encoder` has it, else best-of-epochs with the S1-style dev check of section 3) |
| `:74, 84-85` | `MAX_MINUTES`, `ETA_LIMIT_MINUTES` | `cre3-final` 230 / 200 |
| `:243-246` | `TASK`, `prefix` | `gm761` for `cre3-*` |
| `:312` | `final_job` | route `cre3` from a hand-written, committed `final_configs` entry (config `full-lr1e-5-names`, args = `MJ.grid("cre2")`'s, epoch 1), since `freeze.py:233-234` never replaces the frozen `cre2` entry |
| `eval/training/gm730/budget.py:66` | `GM761_ROUTES` | `("cre2", "cre3")`: same ledger, cap $8.00 / $9.50 |
| `eval/training/gm761/run_measure.sh` | stage `quant`/`runs`/`ce`/`gate` | as the soup branch, with `--run <pulled gm761-cre3-final run>` |

Not touched before TEST passes: `core/`, `variant.rs`, `rerank_eval.py`.

## 7. Slices

| # | kind | content | model |
|---|---|---|---|
| 1 | code (T + E) | section 6 soup + diag edits (edit map is mechanical; `soup.py` is new but small) | sonnet |
| 2 | tests | section 8 behaviours; 6-8 controls | sonnet |
| 3 | verify | fresh agent; `scripts/test-local.sh --base <release branch>`; controls in a throwaway worktree | opus |
| 4 | measure: soup + FIT gate | `soup`, `quant`, `runs`, `ce`, `gate` with `ROUND=r3` (one background script, fail-fast, `uptime` and `time -p` per stage) | sonnet |
| 5 | measure: TEST | r2 design 8, once, only if 4 passes | sonnet |
| 6-9 | fallback G: code, tests, verify, measure (GPU + laptop) | only if 4 fails G2 or G3 or no lam is eligible | sonnet / sonnet / opus / sonnet |
| ship | r2 design 9 | only after TEST passes | as r2 |

## 8. Behaviours the tests slice must pin

1. `soup.py` mix: lam 0 returns F's tensors bit for bit and lam 1 N's
   (params sha256 equal); lam 0.5 equals the elementwise mean on a toy state
   dict; mismatched key sets raise; a wrong params sha256 raises.
2. `select`: picks the largest eligible lam; NL exactly equal to F's ref is
   eligible; name MRR <= C-Fn is not; nothing eligible exits 2.
3. `mix` writes the layout `gm737 quant` reads (both steps, `cp.pass`
   present); its export.json names lam and both source shas.
4. `refit(..., margin=0)` gives the round-2 floors (golden on the toy of
   `test_gm761_d6_diag.py`); with margin > 0 the floor is <= the margin-0
   floor and the in-sample misled is <= target - margin.
5. D5 stays 0 with `--misled-margin 1.5`.
6. `round_gates`: a missing or failing `cm.json` fails G0/C-M; `misledMargin`
   recorded.
7. `run_measure.sh` with `ROUND` unset uses the round-2 names and caches
   (no change to the round-2 replay); `ROUND=r3` uses the r3 ones.

Controls: revert the margin in `refit` (test 4 fails); make `mix` ignore
lam (test 1); drop the eligibility check (test 2); have `round_gates` ignore
`cm.json` (test 6).

## 9. Risks

- **Names given back.** On dev, lam 0.5 keeps 53 % of N's name gain; G3 go
  needs about 60 % on FIT. Rule S-lam picks the largest lam that keeps NL,
  so this depends on where the NL curve crosses F (between 0.5 and 1.0).
- **R3 of the soup.** F fails R3 (+4.6); N passes (-4.0). A soup near F
  could fail it, and rule 3.5m makes R3 slightly worse.
- **Dev vs FIT.** N looked fine on dev and failed G2. The soup at 0.5 has a
  real margin on NL dev (+0.0067 over F), and the rule now demands no loss
  at all, but dev is still a different query population from v2.
- **R5 without the margin.** If Q1 keeps rule 3.5, every CRE arm measured
  so far fails G1-OOF R5; expect the soup to fail it too.
- **Shuffled control degenerate** (both at epoch 0): G4 then checks only
  the pipeline; recorded, not hidden.

## 10. Owner questions

**Q1. How do we set the name "refuse threshold" for the out-of-fold check?**
The search shows "nothing confident found" when a name query's best score is
below a per-language threshold. The threshold is fitted on part of the
evaluation data, then checked on the part it did not see. Today's rule fits
it as high as possible while refusing no more right answers than jina does.
On the unseen part it then refuses about 1.5 points more right answers than
jina. This happened for every CRE model we measured, base CRE included, and
the bound is 1.0 point per language. So under today's rule round 3 will
probably fail this check whatever the model.
- **Margin of 1.5 points (Recommended).** Fit the threshold so it refuses
  1.5 points fewer right answers than jina on the fitting part. The 1.5 is
  measured on old models (F, Fq, base), not on the new one. Benefit: the
  check becomes passable, and users see slightly fewer "nothing found"
  answers when the right one is there. Risk: slightly more wrong answers
  shown with confidence (the round-2 candidate had ample room on those
  checks, the soup is unknown). The rule also changes after round 2's
  failure, but it is fixed before any round-3 number.
- **Keep today's rule.** Benefit: nothing changes after the fact. Risk: the
  round likely ends in a failed check again, at no fault of the model.
- **Report this check but do not gate on it; the in-sample check and the
  single TEST run stay.** Benefit: no new number to justify. Risk: weaker
  protection; TEST becomes the only out-of-sample check of refusals.

**Q2. If the soup fails, spend GPU on the fallback?** The fallback trains the
"full fine-tune with names" setting from round 2 to the end. It was not
picked then because the LoRA one scored higher on names, but it scored
higher on everyday (NL) queries.
- **Yes, automatically, within the cap (Recommended).** About $1.1-1.4
  (worst $3.94); $5.34 remains under the $8 cap. Benefit: no extra round
  trip. Risk: on the development set it looks good, as round 2's candidate
  did before it failed.
- **Ask again after the soup result.** Benefit: you see why the soup
  failed before spending. Risk: a day's delay.
- **No GPU: stop GM-761 if the soup fails.** Benefit: no spend. Risk: the
  name-lookup gain over jina (+7.6 points top-1) stays unshipped.

## 11. How the code facts were found

- g-mesh (main checkout's index, `get_file_outline` / `find_callers`): `find_callers name_fit` -> only
  `gm697_floor_refit.main`; `find_callers tune_beta_on_fit` -> only
  `gm461_learned_verdict.main`; `get_file_outline eval/embedding/gm736/recipe.py`
  -> `cmd_sweep` 119-131, `cmd_export` 134-158, `cmd_gate` 224-248 (Q chain
  entry points, unchanged). None of these files changed on the branch.
- g-mesh could not answer for branch code: `get_file_outline
  eval/embedding/gm761_d6_diag.py` returned "no file ... found in the
  index". The server in this session indexes the main checkout and offers no
  `select_project`, and 39 eval files differ on the branch (`git diff --stat
  main...HEAD -- eval`). The two callers above are therefore incomplete for the branch:
  `gm761_d6_diag.py` also calls `name_fit` and `tune_beta_on_fit` (via its
  arms setup). Branch line numbers came from `grep -n "^def "` on each known
  file and `sed -n` on the functions:
  `gm761_d6_diag.py` (`refit` 431, `oof` 465, `round_gates` 572, `parse_args`
  690, refit calls 824/850-851, outputs 895-903), `run_measure.sh` (stages,
  constants 84-85, cache names 372-381), `train_encoder.py` (`load_model`
  164, `Data` 229, `dev_eval_all` 522, `save_weights` 600, `export_final`
  678, `--init-weights` 1138), `freeze.py` (`select_cre2` 193, `freeze` 230),
  `make_jobs.py` (limits 74/84, routes 97-124, `final_job` 312),
  `budget.py` (ledger 66-78), `gm737/run_measure.sh` (quant 411-517).
- Weights layout, params sha256 and the probe: read from the pulled runs'
  `export.json` / `train.json` and computed by P1.
