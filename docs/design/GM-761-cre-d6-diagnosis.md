# GM-761: why the CRE stack fails the D6 gate (diagnosis design)

Task: GM-761. Source of the failure: GM-759 S45, `docs/results/gm-759-ship-cre.md`
section 3 (on `main`). This note designs the FIT-only diagnosis, the decision
rules that map its outcome to a branch, and the cost of each branch. No TEST
number is produced before the final D6 re-run (section 9).

Line numbers below are on `main` (`git show main:<path>`); release-4.37.0 gets
those files unchanged through the main merge (must-confirm C1).

## 0. Summary

D6 compared CRE l6 beta 40 with CRE floors against jina l6 beta 40 with
shipped floors on eval v2 held-out (TEST). It failed R2 (NL confident-wrong
positives, go +4.9, bound +3.0 point) and R5 (name misled, rust +2.7,
typescript +4.2, bound +1.0 point; pooled upper +3.9, bound +2.0). CRE qat
beta 10 failed R5 the same way and passed R2.

Both metrics mix two things: **ranking** (is the shown top row right?) and
**the verdict** (does the top's cosine clear the language floor?). The
diagnosis separates them on the FIT half, with base CodeRankEmbed as an extra
arm to tell forgetting from a weak base, and pre-registers which branch each
outcome selects.

Prior (stated so the result can contradict it): the pattern looks like
floors. CRE's go floor is 0.38 (equal to the default, the lowest in the
table) and go is the only language where NL CW gets worse, while go name
misled improves by 3.2 points; rust and typescript have the opposite sign
(misled worse, NL CW 17-18 points better). A lower floor shows more wrong
tops (CW up, misled down); a higher one refuses more right tops. GM-737's
embedding-only r@10 on v2 NL (all queries, already published) also shows no
NL forgetting: base CRE -> CRE-ft go 0.715 -> 0.852, python 0.700 -> 0.830,
rust 0.552 -> 0.633, typescript 0.715 -> 0.788
(`gm737/measure/report-info.json`, `recall@10ByLanguage`). Name queries have
no such number for base CRE, and R5 is a name metric.

## 1. Facts the design relies on

| fact | source |
|---|---|
| The verdict is the **cosine top's** cosine vs the floor of the cosine top's language; the shown row is the **blend top** (`logit + beta * cos`). | `gm463_bakeoff.py` `f4_skip` 492-509 (`R.outcome(c, q, hits, lst[0][1])`, `top_language` of `lst[0]`) |
| Stack per-query flags: `misled = positive and rank1 and below`; `cw = not below and not (positive and rank1)`; `rank1` is the blend rank. | `gm461_learned_verdict.py` `per_query_rows` 274-293; its only caller is `main` (g-mesh `find_callers per_query_rows`) |
| gm452 rates: misled over rank-1 positives, CW pos over positives, CW absent over absent pages; stack mode reads only `ho` rows. | `gm452_paired_bootstrap.py` docstring 1-30, `stack_indicators` 103-110 |
| CRE floors (go 0.38, python 0.50, rust 0.44, typescript 0.48, default 0.38) were fitted by `gm697_floor_refit.name_fit(outs, "fit")` on the **embedding-only (cosine-order)** rank-1 name pool, 3% quantile. The stack's rank-1 pool is blend-order, so CE-rescued queries (cosine top wrong, often low cosine) enter the stack's misled denominator but were never in the fitting pool. | `gm697_floor_refit.py` `name_fit` 96-109; `core/src/embedding/variant.rs` 141-143 |
| `CRE_FLOORS` is read only by `mcp::similarity::floor` (and a test at `similarity.rs` 805-809). | g-mesh `find_references CRE_FLOORS` (2 refs, one file) |
| One floor set per variant serves NL and name queries alike. | `variant.rs` 119-137 (`Floors::of`) |
| `gm461` prints held-out tables on every run, `gm697`'s CLI prints held-out stats: neither CLI may be run in the diagnosis. Their functions can be imported. | `gm461` `main` 665-842; `gm697` `stats` 112-157 |
| FIT/TEST split: sha256(id)[0] odd = TEST, for name and NL queries (gm461 stops if the harness flag disagrees). Data: `eval/embedding/v2/queries/*.jsonl` (+ `mechanical/`), runs and caches under `.data/g-mesh/g-mesh-eval-data/v2/work/`. | `gm697` `name_held_out` 63-65; `gm461` `features` 92-134 |
| Runs present: `runs/jina-v2-base-code-int8-structured`, `runs/gm737-cre-full-int8sq-structured` (CRE-ft), `runs/coderankembed-int8sq-structured` (base CRE, re-run by GM-737). | `ls v2/work/runs` |
| Rust CE caches: `rerank_cache_gm700_rust` (l6) and `rerank_cache_gm741_qat` (qat) each hold 163,598 pairs (jina's window alone is 102,917), so CRE-ft windows are cached for both CEs. Base CRE windows are not known to be cached. | entry count of the six per-corpus files; `gm-700-rust-quality.md` |
| Rust CE scoring path: `gm700_rust_pairs.py dump --st-runs <run>` -> ignored test `dump_logits_for_the_offline_eval` (`rerank.rs` 1511) -> `gm700_rust_pairs.py import`. 102,917 pairs took 1884 s real (user 7061 s) at load 10-22. | `gm-700-rust-quality.md` line 8 |
| GM-759 per-query JSONL and `cre_floors.json` are gone (scratchpad cleared); the measure slice regenerates them. | `ls .../gm759s45` |

FIT counts (queries per side, computed from the query files):

| population | go | python | rust | typescript |
|---|---|---|---|---|
| NL positive FIT | 146 | 175 | 169 | 149 |
| NL absent FIT | 42 | 43 | 38 | 45 |
| name positive FIT | 74 | 74 | 157 | 154 |
| name absent FIT | 74 | 78 | 175 | 155 |

(`rust_is_prose` moves a few authored queries to the name population; the
diagnosis uses gm461's population split.) Granularity: one go name query is
about 1.5 points of misled on FIT, so a per-language R5 point bound of +1.0
there means "no extra misled query".

## 2. Arms

All FIT half only. Every arm is stack F4 (blend order, verdict = cosine top
vs floor), K = 30.

| id | embedder run | CE | beta | floors | cost |
|---|---|---|---|---|---|
| J40 | jina int8 structured | l6 | 40 | shipped (`similarity.rs`) | cached |
| J20 | jina | l6 | 20 | shipped | cached (informative: the jina beta GM-759 ships) |
| F | CRE-ft int8 | l6 | 40 | CRE (`variant.rs` 143) | cached |
| Fq | CRE-ft int8 | qat | 10 | CRE | cached (qat, cheap) |
| B | base CRE int8 (`coderankembed-int8sq-structured`) | l6 | FIT-tuned (`gm461.tune_beta_on_fit`, FIT only) | base's own `name_fit` FIT floors (same recipe that gave CRE-ft's) | one Rust CE scoring pass (~30-40 min) |
| Fm | CRE-ft | l6 | 40 | jina-matched cosine-pool floors (`gm697.matched_floors`, in process) | cached (informative: would the existing matched tool have helped?) |

Base CRE with qat is left out: it needs a second Rust scoring pass and does
not change any rule.

## 3. Decomposition method

For each arm, population P (NL, NAME) and language L, on FIT:

**3.1 Ranking metrics (no floor involved).**
- `a` = top-1 accuracy of the shown row: share of positives with blend rank 1.
- r@10, MRR (blend order).
- Embedding-only top-1 and window recall@30 (expected row in the cosine
  top-30): splits a ranking change into "the embedder put the right row in
  the window" vs "the CE picked it".

**3.2 Separability (no floor involved).**
- AUC_pos: AUROC of cos1 (cosine top's cosine) separating positives with a
  right shown row (rank 1) from positives with a wrong one. This is what any
  floor can exploit for the CW-pos/misled trade-off.
- AUC_abs: AUROC of cos1 separating right-shown positives from absent pages.

**3.3 Exact split of the CW-pos delta.** With `s` = P(cos1 >= floor |
positive, not rank 1), CW pos = (1 - a) * s. For candidate c vs base b:

    dCW = -(a_c - a_b) * (s_b + s_c) / 2      ranking term
          + (s_c - s_b) * ((1 - a_b) + (1 - a_c)) / 2   verdict term

The sum is exact (control D3). Misled = P(cos1 < floor | rank 1) is a pure
verdict rate, but ranking changes its pool (CE-rescued rows), so it is read
through 3.4.

**3.4 Oracle-floor feasibility (the deciding measurement).** For each
language L, sweep the CRE arm's floor f_L over 0.20-0.80 in steps of 0.01
(other languages at their current floor; lookup by cosine-top language as the
product does) and compute on FIT, against J40 at shipped floors:

- dR2_L(f) = NL CW pos_L(c, f) - NL CW pos_L(J40)
- dR5_L(f) = name misled_L(c, f) - name misled_L(J40)
- plus the pooled R1, R3, R5 deltas with the swept floor in place.

Feasible set `Feas_L` = {f : dR2_L(f) <= +3.0 and dR5_L(f) <= +1.0}. An empty
set means **no floor rescues language L on FIT even in-sample**: the limit is
in the scores (ranking or separability), not in the floor value.

**3.5 Refit rule and its out-of-fold check.** Rule "stack-matched misled":
f_L = the largest 2-dp floor whose FIT **stack** name misled_L is <= J40's
FIT stack name misled_L (equal false refusals on the pool the gate actually
counts). It differs from GM-759's fit in one way only: the pool is the blend
rank-1 pool, not the cosine one. Out-of-fold estimate: 5 folds over FIT
queries, stratified by population x language, seed 761; fit f_L on 4 folds,
score dR2/dR5/R1/R3/R5 on the fifth, pool the out-of-fold flags. This
estimates what TEST would see without touching TEST.

**3.6 Intervals.** Paired bootstrap over FIT query ids, stratified by
language (gm452's scheme: `vector`, `paired`, `run` imported, not edited),
seed 761, 10,000 resamples, percentile 95%. Reported for every delta in 3.1-3.5
(AUC deltas and the two split terms included), for F, Fq, B, Fm vs J40, and
B vs F (forgetting).

## 4. Pre-registered decision rules

"Failing cells" = go R2, rust R5, typescript R5, pooled R5 (and any other
cell that fails on FIT for arm F).

| id | condition (FIT, arm F unless stated) | branch |
|---|---|---|
| **D-F floors** | every failing cell passes **out-of-fold** under the 3.5 refit (per-language point bounds; pooled R1/R3/R5 upper bounds), and R1/R3 still pass | **2: refit CRE floors** with rule 3.5 on all of FIT; no GPU. Then section 9. |
| **D-Fm floors, marginal** | every failing language has `Feas_L` non-empty in-sample, but some cell fails out-of-fold | owner question Q3: apply branch 2 anyway (cheap; risk: TEST fails again) or go to D-M |
| **D-M model** | some failing language has `Feas_L` empty in-sample | **3: another fine-tune round**; which kind by D-R / D-S, which recipe by D-X |
| D-R (inside D-M) ranking | that language's top-1 delta F - J40 has CI upper < 0, or the ranking term of 3.3 is > +1.5 pts with CI excluding 0 | round weights that language's queries (and name queries for an R5 language) |
| D-S (inside D-M) separability | top-1 not worse (CI includes or exceeds 0) and AUC_pos or AUC_abs delta F - J40 has CI upper < 0 | round targets score calibration: GM-738's absent term (`--absent-weight`) plus name queries; no extra ranking weight |
| **D-X forgetting** (inside D-M) | for the failing language B beats F with CI excluding 0 on top-1 or AUC_pos, or `Feas_L(B)` is non-empty while `Feas_L(F)` is empty | **LoRA (or regularised full fine-tune) of the single CRE model, merged and int8-quantised on the GM-737 path** |
| D-W weak base (inside D-M) | not D-X (B no better than F) | reweighted full fine-tune round (names + the failing languages, Go first) |
| **D-G Go specialist** | go is in D-M and after the branch-3 round go still fails on FIT, or the round reaches go's bounds only by losing >= 2 pts FIT r@10 or top-1 on another language | **4: one Go-only int8 50-100 MB embedder vs CRE on Go FIT** (owner: "Опыт с Go по итогам диагностики"). Not triggered by D-F. |
| stop | a control in section 6 fails, or base-arm reproduction is off | no branch; report |

Notes on the rules:
- Go is diagnosed with the same rules; D-G only fires after a branch-3 round
  has shown that the shared model cannot fix go without hurting the others
  (the observable form of "capacity limit").
- R4 (CW absent = 0) is not a rule here: floors change, as in D6.
- The TEST-derived GM-759 M2 fact "largest rust floor with TEST misled <= 3%
  is 0.39" is not an input to any rule or refit.

## 5. GPU cost per branch (from the GM-737 ledger, `gpu-runs/*/cost.json`)

GM-737 on g5.2xlarge spot, us-west-2c, $0.9103/h: grid 0.9767 h $0.8993
(two configs, lr 1e-5 and 2e-5), final 1.3492 h $1.2421; total $2.141
(cap $8.00, hard stop $9.50). December ledger pulled so far: $2.3895 (GM-738)
+ $0.8993 + $1.2421 = **$4.53**; month rule $45, kill switch $50.

| branch | GPU work | estimate | proposed cap / hard stop |
|---|---|---|---|
| 2 floors | none | $0 | - |
| 3 reweighted round (D-W / D-R / D-S) | grid of 2 weightings + 1 final, same instance and recipe as GM-737 | ~$2.2 (2.3 h); `budget.py` worst case as GM-737's ~$5.7 | $8.00 / $9.50 (as GM-737) |
| 3 LoRA (D-X) | grid of 2 (rank 16 vs 32 or lr) + 1 final; same forward cost, fewer trainable params | ~$2.0-2.2 | $8.00 / $9.50 |
| 4 Go specialist (D-G) | one run of a small model on Go-only training data | ~$0.5-1.3 (<= 1.35 h) | $3.00 / $4.00 |
| all of 3 + LoRA + 4 (worst realistic) | | ~$5.5 | December total ~$10 of $45 |

QAT is not budgeted: the GM-737 recipe passed int8 at Q1 without QAT; a new
round runs the same Q1 gate and asks the owner before QAT.

## 6. Controls of the diagnosis script

| id | control | fails when |
|---|---|---|
| D1 | TEST guard: the loader drops `ho` rows before any metric; a planted held-out row in a unit test raises | any held-out row reaches a metric, or a TEST number is printed |
| D2 | per-query flags of J40 and F equal `gm461.per_query_rows` restricted to `ho == False`, computed in process (no gm461 CLI) | any flag differs |
| D3 | ranking term + verdict term == dCW per language, \|diff\| <= 1e-12 | identity broken |
| D4 | `name_fit(F, "fit")` reproduces `CRE_FLOORS` from `variant.rs` 143 (parsed, never typed) | mismatch: stop, the arms are not the shipped CRE |
| D5 | J40 self-match under rule 3.5: dR5 = 0 on every language | non-zero |
| D6 | arms differ: blend top-1 differs F vs J40 and B vs F on > 0 FIT queries; Fq vs F too | 0 differences (arms ran the same model) |
| D7 | shuffled right/wrong labels: AUC_pos CI covers 0.5 for F | it does not |

## 7. Wall time on this Mac (estimate; the measure slice records `uptime` and `/usr/bin/time -p`)

| step | estimate |
|---|---|
| debug test build of core for the Rust CE dump (APFS clone of a warm `target/` if one exists) | 5-20 min |
| base CRE l6 pairs: dump + Rust scoring (~103k pairs) + import | 30-40 min at load 10-20 (GM-700: 1884 s) |
| diagnosis script: 6 arms x setup (~60 s each, GM-759 gm461 runs were 54-66 s real, CPU-bound) + sweeps + 5-fold refit + bootstrap 10k | 10-20 min |
| total | **~1-1.5 h** at load < 20; up to ~3 h at load 50+ |

One background script, fail-fast, one summary file (standing rules).

## 8. Edit map for the measure slice

| file | lines (main) | change |
|---|---|---|
| `eval/embedding/gm761_d6_diag.py` | new | FIT-only loader (via `gm701_floor_or_blend.setup` 44, `gm461.features` 92-134, `arm_outs` 140-153, `load_floors` 499-512, `tune_beta_on_fit` 515-519, `gm697.name_fit` 96-109, `matched_floors` 217-220); metrics 3.1-3.2; split 3.3; sweep 3.4; refit + 5-fold 3.5; bootstrap via `gm452` `vector`/`paired`/`run` (imported); controls D1-D7; writes `diag.json`, `diag.md`, `floors_refit.json` (flat `{lang: floor}`, the format `gm461 --floors-json` reads) |
| `eval/embedding/test_gm761_d6_diag.py` | new | D1 (planted held-out row), D3 identity on a toy, sweep/feasibility on a toy, fold determinism (seed 761), rule-3.5 tie behaviour |
| `eval/embedding/gm700_rust_pairs.py` | none | run `dump`/`import` with `--st-runs runs/coderankembed-int8sq-structured --ce l6` into a **copy** of `rerank_cache_gm700_rust` (new dir `rerank_cache_gm761`), never the original |
| `core/src/embedding/rerank.rs` | 1511 | none; run the ignored test with `RERANK_DUMP_IN/OUT` |
| GM-759 code (`gm461`, `gm452`, `gm697`, `gm463`, `variant.rs`) | - | none in the diagnosis |

Follow-up edits by branch (each its own slice, not the measure slice):
- Branch 2: `core/src/embedding/variant.rs` 141-143 (`CRE_FLOORS`), the
  pinned test `core/src/mcp/similarity.rs` 805-809, and the ADR 0045 note on
  how CRE floors are fitted (stack pool).
- Branch 3: `eval/training/gm730/train_encoder.py` `Data` 204-291
  (per-language / name upweighting: no such option exists), batching 876;
  new jobs cloned from `eval/gpu/jobs/gm737-cre-final*.toml`.
- LoRA: `train_encoder.py` 1040-1041 (LoRA refused for non-jina),
  `load_model` 143-153 (CRE target module names), `export_final` 579-635
  (`merge_and_unload` at 586 precedes the CRE weight save at 589), the
  refusal test `test_gm737_cre.py` 541.
- Go specialist: a separate design (model choice, Go training subset).

## 9. Final D6 on TEST (exactly once)

After the chosen branch, rerun GM-759 S45's commands unchanged
(`gm461_learned_verdict.py ... --floors-json <new floors> --beta B
--per-query-out`, then `gm452_paired_bootstrap.py --base-stack
pq_jina_b40.jsonl --stack pq_cre.jsonl --seed 759 --resamples 10000`) with
the same R1-R5 bounds. One run; no tuning after it. If it fails, the result
is reported, not iterated on TEST.

## 10. What changes / must confirm

What changes: nothing shipped until a branch is chosen. The diagnosis adds
one eval script and its test, and one copied CE cache dir.

| id | must confirm | when |
|---|---|---|
| C1 | after the main -> release-4.37.0 merge, the files of section 8 match `main` at the cited lines | measure, first step |
| C2 | `gm701.setup` accepts the base CRE run with the new cache, and CRE-ft l6/qat windows are fully cached (no `KeyError`) | measure |
| C3 | base CRE run's variant fingerprint is current (GM-737 re-ran it after the data move) | measure |
| C4 | D4: `name_fit` on CRE-ft gives 0.38/0.50/0.44/0.48, and whether go 0.38 is fitted or a fallback to the default | measure |
| C5 | the training set has no name-shaped queries (affects branch 3: names need a generator) | branch-3 design |
| C6 | CRE (NomicBERT) LoRA target module names | LoRA design |
| C7 | owner's "LoRA в диагностику" read here as: LoRA is the forgetting branch of this task; teacher distillation is a separate task | owner (Q4) |

## 11. Owner questions

- Q1 GPU budget: approve a GM-761 ledger cap of $8.00 / hard stop $9.50 for
  branch 3 or LoRA (about $2.2 expected), plus $3.00 / $4.00 for the Go
  specialist if D-G fires? December spend so far is $4.53 of $45.
- Q2 If D-F (floors) wins: ship the refit floors straight to the TEST re-run
  with no GPU spend (recommended), or also run a branch-3 round "for margin"?
- Q3 If D-Fm (feasible in-sample, fails out-of-fold): try floors first
  (cheap, may fail TEST and spend the one TEST run) or go straight to a
  fine-tune round?
- Q4 Confirm the LoRA reading in C7.
