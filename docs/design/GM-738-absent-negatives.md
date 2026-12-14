# GM-738: retrain the fine-tuned embedder J with absent-aware negatives (design)

Design slice GM-738/S1, 2026-11-22, branch `feat/GM-738-absent-aware-negatives`
off release-4.36.0. No training, no GPU, no eval run. Two read-only probes over
stored vectors and rankings (section 9), 1-3 s each.

## 0. Summary

- **Problem.** J (GM-730 route J, `gm730-jina-full-int8-structured`) ranks
  better than the shipped embedder (v2 NL MRR 0.380 -> 0.501) and, at equal
  false alarm, cuts embedder-level confident-wrong (CW) on positives by
  -15.6 pts. It did not learn to say "nothing here": CW on absent queries is
  unchanged (+0.6 [-8.3, +9.5]); the L6 reranker and the F4 verdict recover
  none of it (`docs/results/gm-452-fine-tune.md`).
- **Why the recipe cannot learn it.** J's loss is InfoNCE per query. A
  softmax over one query's documents does not change when every score of that
  query moves by the same amount, so the loss never compares the score of one
  query with the score of another. A floor does exactly that: one number per
  language separates "best hit of a query with an answer" from "best hit of a
  query without one". Nothing in training ever saw a query without an answer.
- **Recommended design (one line each):**
  - Data: **mined cross-repo transplants**: a GM-456 query of repo X posed
    against another training repo Y, judged absent in Y by the GM-456 judge;
    1,000 per language for train, 150 per language for dev, half of them hard
    (section 1, D1).
  - Loss: **in-batch pairwise ranking** between the best cosine of an absent
    query and the gold cosine of a positive query of the same language,
    weight lambda in a 4-point grid that includes lambda = 0 as a J replica
    (section 2, D2).
  - Budget: GM-738 cap **$7.50**, hard stop **$9.00**, its own ledger
    (estimate $3.6; section 3, D3).
  - Go rule: a cheap embedder gate (J' vs J), then **D3 at a matched false
    alarm** (J' floors refit so each language's FIT false-alarm rate equals
    what the shipped floors give the shipped embedder), D3 as-is reported
    alongside. Owner approval needed (section 4, D4).

## 1. The absent-negative data source

### Today

GM-456 v0.4-full has 23,798 queries over 3,990 targets in 24 repos (20,600
train in 18 repos, 3,198 dev in 6 repos; `g-mesh-data/gm456/v0.4-full/card.md`).
Every query has an answer. Eval v2's absent queries are 83 per language,
written by an agent as "plausible behaviour for the domain that the corpus
does not implement", proven absent by grep and structural lookup
(`docs/architecture/embedding-eval.md:111`, D3 step 4). Example: `gin-a01`
"rate limit requests per client IP".

### The change

A training absent row is a query text, a repo Y it is absent from, and a list
of Y's nodes judged not to answer it (the documents whose cosine must stay
low).

### D1. Where the absent queries come from

**Option A, mined transplants (Recommended).** Take a GM-456 query written
for repo X and pose it against another repo Y of the same split. Example: the
ky (TypeScript HTTP client) query "retry a failed request with a growing
delay between attempts" posed against mini-redis. Steps:

1. Donors: every query of every other repo of the same split, any language
   (a behaviour query names no language). At most one query per (donor
   target, Y), so the six paraphrases of one target do not all land in Y.
2. Score each (query, Y) by the base int8 max cosine over Y's nodes, from the
   stored mining vectors (`mine/work/runs/jina-v2-base-code-int8-structured/<repo>/`
   `vectors.bin` and `query_vectors.bin`; no new embedding).
3. Two tiers per language, seed 738: **hard** = max cosine at or above the
   base D6 floor of Y's language (go .51, python .47, rust .57, typescript
   .46); **random** = uniform over the rest. 50% each, spread evenly over the
   repos of the language.
4. Candidates per row: base int8 top 10 plus BM25 top 10 of the query in Y,
   capped at 15, frame nodes only (as `mine.py` does).
5. Judge (Sonnet 5.5, `--effort low`, the GM-456 blind CLI route): the
   "target" shown is X's code, the candidates are Y's nodes, a variant prompt
   `prompts/judge_absent.md` says the candidates come from another repository.
   The row is kept only when **every** candidate is `non-answer`; any
   `answers` or `partial` drops it.
6. Over-sample 1.5x per tier to absorb judge drops; keep the first rows in
   seeded order up to the target count.

Counts: **train 1,000 per language** (4,000; ratio to positives 1:5, eval
v2 is 1:4), **dev 150 per language** (600). Dev rows use dev donors and dev
repos only, so a dev absent text is never a training text.

Supply, probed (section 9, probe 1): 300 donors sampled per donor repo, base
int8. Share of transplants at or above the D6 floor: train go 13.8%, python
56.4%, rust 15.7%, typescript 26.6%; the leanest repo, bytes, 4.2%. With the
full donor pool (~20k train queries per Y) every train repo has more than
800 hard transplants, so 125-250 hard rows per repo is available before
judging. Dev is thinner: mini-redis 5.3% of 1,500 sampled (about 160 hard
with the full pool).

Hardness against eval, same probe: eval v2 absent top-1 cosine median go
.482, python .526, rust .532, typescript .475, and 30 / 76 / 37 / 60% of them
clear the base D6 floor. Random transplants sit lower (train median .399 /
.485 / .471 / .398), so a random-only set would be easier than eval; the
hard tier is what brings it to eval's level. The 50% share is fixed here,
not tuned on eval.

- Benefit: no generation (the texts exist, have passed the GM-456 leak guard
  and judge already once); the judge and blind CLI exist; hardness is chosen
  by the model the training starts from.
- Risk: (a) false absents: a hard transplant is most likely to be really
  answered in Y (cobra and urfave-cli are both CLI libraries); the judge sees
  only the top 15 candidates, while eval proved absence by grep. Measured by
  the sample check (must confirm M2). (b) A transplanted text is specific to
  X ("register a persistent pre-run hook on a command"), so the set holds
  fewer "in-domain but missing" queries than eval.

**Option B, generated in-domain absent queries.** Opus 5.5, blind CLI, is
given a repo's README and top-level module list and writes behaviours the
repo plausibly lacks ("connection pooling" for ky); the same judge checks
absence on top-15 candidates.

- Benefit: the closest match to how eval absent queries were written.
- Risk: a new prompt and generation step (about 100 Opus calls plus judging);
  a README-only generator often names features the code has, so the drop rate
  is unknown; new texts need the full leak guard; a style shift from the
  GM-456 texts.

**Option C, A plus B, half each.** Benefit: covers both shapes. Risk: the
cost and unknowns of B, and two sources to audit.

Recommendation: A. B is the fallback if the dev absent metric (section 2.4)
does not move with A.

### Leakage protection against eval v2

| check | how | where |
|---|---|---|
| repos | train and dev repos are the GM-456 24, disjoint from the 6 eval corpora (leak guard check 1, card.md) | unchanged |
| query text vs every eval query (positive and absent) | the GM-456 leak guard, checks 4 (word Jaccard >= 0.4) and 5 (int8 cosine >= 0.90), rerun on the absent rows: `leak_guard.run_guard` | `eval/training/leak_guard.py:475-547` |
| concept closeness to eval **absent** queries | new, stricter: drop an absent row whose int8 cosine to any eval v2 absent query is >= 0.85. Eval absent concepts ("CORS middleware" for gin) are what the model is graded on; a training row of the same concept in another repo is not a text leak but would teach that exact concept | new constant next to `COSINE` (`leak_guard.py:64`) |
| candidate code | guard checks 2-3 (exact and shingle near-duplicate of eval spans) on every candidate key | `leak_guard.code_hits`, `:412` |
| generator blindness | option A writes no text; option B would use `claude_cli` blind flags (GM-456 2b.3) | - |
| selection | tiers use only training-repo vectors and base D6 floors; no eval ranking, floor or held-out id is read | `absent.py` (new) |
| dev vs train | dev rows: dev donors into dev repos; train rows: train donors into train repos | `absent.py` |

The 0.85 threshold is provisional: the build prints the distribution of the
nearest-eval-absent cosine and the drop share; more than 5% dropped goes to
the owner (M4).

## 2. The loss term

### Today

`train_encoder.train_step` (`eval/training/gm730/train_encoder.py:188-234`):
per batch of 32 queries, InfoNCE at tau 0.05 over the gold, 7 sampled hard
negatives per query and every other in-batch document, plus alpha x KL to the
RR-T teacher. J's frozen config is `full-lr1e-5-a0`: **alpha = 0, so no
distillation term is in the J recipe**. Best epoch by dev MRR: epoch 1 of 2
(0.5448; epoch 2 0.5315), 28.3 min of training per config on g5.xlarge,
224 documents per step (grid run `gm730-jina-grid-7e52ebacef05`, `train.json`).

### The change

Each step adds A = 8 absent rows (sampled from the train absent file by a
separate generator `[seed, epoch, "absent"]`, so the positive batches and
hard negatives are exactly J's) with k = 7 of their judged candidates each:
+56 documents per step, +25%. Let:

- `s_pos(q)` = cos(q, gold of q), for each positive query q of the batch;
- `s_abs(a)` = max over a's own candidates of cos(a, d) (hard max: the floor
  reads the top hit, nothing softer).

### D2. The form of the absent term

**Option L1, hinge on a fixed floor** (the task's wording):
`max(0, s_abs(a) - (f_L - m))` with f_L J's D6 floor.
- Benefit: simple; literally "push below the floor".
- Risk: fatal. InfoNCE ignores a shift of all a query's scores, so the model
  can satisfy the hinge by lowering every cosine, positives too. Floors are
  refit after training (D6), so a uniform drop buys nothing. Example: every
  cosine falls by 0.1; the hinge is happy; the refit floors fall by 0.1; CW
  absent is unchanged.

**Option L2, two-sided fixed floor**: the L1 hinge plus `max(0, (f_L + m) - s_pos(q))`.
- Benefit: anchors the scale; easy to read.
- Risk: two constants (f_L from which model? m?) that the refit throws away;
  vague positives whose gold cannot clear f_L + m pull against InfoNCE.

**Option L3, in-batch pairwise ranking (Recommended)**: for every pair
(absent a, positive q) of the same language in the batch,
`softplus((s_abs(a) - s_pos(q)) / tau_p) * tau_p`, tau_p = 0.05, averaged
over pairs; no pair in a language, no term.
- Benefit: no constants; it scores exactly the overlap a floor has to cut
  (best hit of an absent query vs the gold of a positive), and it is invariant
  to the shift that defeats L1. It also pushes gold cosines up, which InfoNCE
  wants anyway.
- Risk: it optimises the whole overlap (an AUC), while the D6 floor cares
  about the low end of positives (3% quantile); a batch of 32 has 4-13
  positives per language, so the pairs are few and noisy.

**Option L4, a "nothing here" column**: one learnable threshold t_L per
language added as an extra logit to every softmax; the positive's target is
its gold, the absent query's target is the threshold (SQuAD 2.0 no-answer).
- Benefit: one loss, a learned per-language threshold.
- Risk: new parameters that do not ship (floors are refit anyway), coupling
  with tau, untested here.

Total loss: `L = InfoNCE + lambda * L_abs` (+ alpha * KL, alpha = 0 frozen).
If alpha > 0 were ever used, the KL is a softmax over one query's window,
also shift-invariant, and absent rows have no window; the two terms do not
fight. Distillation stays out: alpha 0.5 lost on dev in GM-730 (0.5294 vs
0.5448) and doubles the step (971 documents).

### 2.3 Grid (pre-registered; frozen J config otherwise)

`--mode full --lr 1e-5 --tau 0.05 --alpha 0`, 2 epochs, batch 32, 8 docs
per query, max len 64/256, bf16, `--grad-checkpoint`, seed 730 (J's), plus:

| config | lambda | role |
|---|---|---|
| `abs-l0` | 0 | J replica and control: absent rows are not even forwarded, so the step is J's; dev MRR at epoch 1 must be 0.5448 +- 0.003 (C-J0) |
| `abs-l0.5` | 0.5 | |
| `abs-l2` | 2 | |
| `abs-l8` | 8 | |

Scale check for lambda: at tau 0.05 a violated pair with a 0.1 gap costs
about 0.1 (`softplus(2) * 0.05`); InfoNCE at J's start is about 1-3. 0.5-8
spans both "nudge" and "dominant".

### 2.4 Dev metric and selection (pre-registered)

`dev_eval` (`train_encoder.py:253-261`) adds, per epoch:

- **dev CW-absent**: per language, floor = `fit_floor` at 3% (the D6 rule,
  `shipped_floor_rates.py:163`) over the top cosine of dev positives whose
  top hit is right; CW-absent = share of dev absent rows whose max cosine
  over **all** nodes of their dev repo clears it. Pooled = mean of the four
  languages.
- Per-query indicators are stored, for a paired bootstrap (clustered by
  donor target, 10,000 resamples, seed 738).

Selection: among all (config, epoch >= 1) with dev MRR >= C-J0's best dev
MRR - 0.010, the lowest pooled dev CW-absent; ties to the higher MRR, then
the config name. `abs-l0` keeps J's rule (best MRR) so it replicates J.

## 3. GPU budget and stop rules

Ledger: the pulled runs' `cost.json` sum is **$13.77** (24 runs, all
November: GM-436 parity $0.52, smoke $0.47, GM-730 $12.27, GM-734 $0.51), plus
GM-457's FIS and kill-switch tests outside the ledger (~$0.3). The
`gpu-training-50` kill switch is $50 per month with hours of lag: a backstop,
not this task's cap.

| job | content | estimate | `max_minutes` / ETA limit | worst case (g5 $0.92/h, 5 min boot x 5 attempts) |
|---|---|---|---|---|
| `gm738-jabs-grid` | 4 configs x 2 epochs: 28.3 min x 1.25 (+25% docs) = ~35 min each, dev eval seconds | 140 min, $2.2 | 240 / 210 | $4.06 |
| `gm738-jabs-final` | winner + shuffled control, each exported, int8, C-P, C-P2 (J's final: 81 min) | 95 min, $1.5 | 180 / 150 | $3.14 |
| **GM-738 cap** | | **$3.7** | | **$7.50**, hard stop **$9.00** |

Families: g5 first; g6 (L4, time x1.6, $0.70/h) fits the caps; g6e (L40S,
$2.00/h) does not (grid worst $5.6) and needs the owner.

### D3. Caps and ledger

- **Recommended:** a separate GM-738 ledger (`gm738-*` runs only) with the
  caps above. Benefit: GM-730's $20 "no new job" rule would otherwise refuse
  the grid ($12.78 GM-730 spend + $4.06 worst = $16.84, then the final at
  $20.0). Risk: two ledgers; the month total is printed by `budget.py` next
  to each check so the $50 switch stays in view.
- Alternative: raise GM-730's $20 to $25 and run as route `jabs` under it.
  Benefit: no budget code change. Risk: mixes a closed task's cap with a new
  one; one more owner raise later.

### Stop rules (pre-registered)

- **S0 data:** the absent sample check (M2) finds a false-absent rate above 5%
  (point) or a Wilson upper bound above 10% -> no GPU job; the data is fixed
  first (drop the hard tier's top band or widen the judge's candidates).
- **S1 replica:** `abs-l0` dev MRR at epoch 1 outside 0.5448 +- 0.003 -> the
  path changed; stop after the grid, diagnose, no final.
- **S2 probe:** a job's ETA above its limit -> the existing probe stops it
  (exit 76).
- **S3 money:** `budget.py` refuses a job whose worst case passes the GM-738
  cap; at $9.00 cumulative everything stops and `verify-clean` runs.
- **S4 dev gate (before the final job):** the selected (config, epoch) must
  have pooled dev CW-absent lower than `abs-l0`'s selected epoch, paired
  upper bound < 0 **and** point <= -5 pts, at dev MRR within the 0.010 band.
  Fails -> no final job, the task reports "the absent term did not move dev"
  and option B of D1 is the next question.
- **S5 shuffled control** (J's C-S): the shuffled model must not beat base
  on v2 (lower bounds of dMRR and dr@10 <= 0). Absent rows stay as they are in
  the shuffled run. Beats base -> invalid.
- **S6 launcher incident** as GM-730: halt everything until the owner reviews.

## 4. The pre-registered go rule

### Today: D3 (GM-452, owner 2026-11-21)

J + L6 vs today's stack (base int8 + L6 quint8 + F4, shipped floors, beta 40),
held-out NL, paired bootstrap seed 398, 10,000 resamples: CW positives pooled
upper < 0 and point <= 0 in every language; CW absent pooled upper <= +5
pts; name misled <= 3% per language at the candidate's floors (embedder,
`shipped_floor_rates --after`). The candidate's floors are its D6 refit
(3% FIT quantile; ~5% held-out false alarm).

### What D3 as-is asks of a retrained model

Today's stack runs at the shipped floors: 21.7% NL false alarm, 22.6% CW
absent (37/164). The candidate runs at ~5% false alarm. GM-452's J stack had
a CW-absent CI half-width of ~8.5 pts, so passing the absent clause needs a
point of about -3.5 pts or better: J' + L6 at **~19% CW absent at ~5% false
alarm**, where both the base and J sit at 52%. That is a fix of the whole
absent problem, not an improvement. GM-452's own correction says the +29.9 pts
was an operating-point difference, not a model one.

### D4. The go rule

**Stage A, embedder gate (all options; cheap, laptop, no reranker):** J' vs J,
both at their own D6 floors, v2 held-out NL, `gm452_paired_bootstrap.py`
embedder mode: CW absent pooled upper < 0; CW positives pooled upper <= +3
pts (J's gain is not given back); v2 NL MRR J' >= J - 0.010 (point). Fails ->
no-go, and the ~92 min of L6 re-scoring is not spent.

**Option B0, D3 as-is after stage A.**
- Benefit: no change to a pre-registered rule.
- Risk: near-unpassable by construction (above); a predictable no-go would
  say nothing about whether the absent term worked.

**Option B1, D3 at a matched false alarm (Recommended).** Same four clauses
and thresholds, same bootstrap; only J's floors change: per language, the FIT
pool D6 uses (FIT NL plus mechanical name rank-1 positives) is cut at the
rate r_L at which the shipped floors cut the **base** model's FIT pool,
instead of at 3%. Probe 2: r_L = go 9.3%, python 9.7%, rust 2.7%,
typescript 8.4%; for J today this would give floors .55 / .57 / .53 / .54
(vs D6 .49 / .52 / .53 / .48). One extra clause: the J' stack's held-out NL
misled is at most today's + 2 pts pooled (otherwise the match failed and the
comparison is void). D3 as-is (B0) is computed and reported next to it.
- Benefit: compares like with like, which is what D2 ("Переподобрать при
  равных ложных тревогах") asked for at the model level; a pass means J' can
  ship at the floors measured.
- Risk: it is a revision of a pre-registered rule and needs the owner's
  approval before any GPU spend; the floors are higher than D6, so the name
  misled clause (<= 3%) becomes harder (J at shipped floors had 5.9%), which is
  a real shipping constraint, not an artefact.

**Option B2, stage A alone decides.**
- Benefit: measures exactly what GM-738 changes; cheapest.
- Risk: a "go" does not mean shippable; D3 is deferred to the ship task.

## 5. Edit map for the code slice

Data and pipeline (new dir `eval/training/gm738/`):

| file:lines | change |
|---|---|
| new `eval/training/gm738/absent.py` | `select` (donor pool, tiers, seed 738, one query per (donor target, Y)), `candidates` (int8 top 10 from stored vectors, node id -> key via `mine.snapshot_maps` `eval/training/mine.py:113-123`; BM25 top 10 by `debug-embed-eval run` on an eval dir laid out like `mine.prepare_eval_dir` `:83-95` and `run_arms` `:97-111`, records with `kind = "absent"`, `expected = []`), `verdicts` (keep only all-`non-answer`), `export` (`train.jsonl`, `dev.jsonl`, `manifest.json` with sha256s, `card.md`) into `g-mesh-data/gm738/absent-v1/` |
| `eval/training/judge.py:88-127` (`target_block`, `build_requests`) | a `prompt` / `per_request` already parametric; add the one-query-per-target pack form for absent rows (pack 20 rows) |
| new `eval/training/prompts/judge_absent.md` | `judge.md` with "candidates come from a different repository; `answers` or `partial` if any candidate would serve" |
| `eval/training/leak_guard.py:62-70, 475-547` | `ABSENT_COSINE = 0.85` check against eval absent texts only; run on absent rows |
| new `eval/training/gm738/run_measure.sh` | `--dry`, `data`, `freeze`, `eval` steps as GM-730's (bash, fail-fast, one summary file) |

Trainer (`eval/training/gm730/train_encoder.py`, flags default off):

| lines | change |
|---|---|
| 1-50 | docstring: the absent term |
| 126-157 `Data.__init__` | `--absent-dir`: load train/dev absent rows, check the manifest sha256, drop candidates without text (as for negatives) |
| 158-164 `sample_negatives` | reuse for absent candidates with generator `[seed, epoch, 1, ai]` |
| 188-234 `train_step` | lambda > 0: sample A absent rows, forward them and their candidates, `s_abs`, `s_pos`, same-language pair mask, L3 term; return `abs` |
| 244-261 `dev_rank`, `dev_eval` | dev absent rows: max cosine over their repo's dev nodes; per-language 3% floor on right-top dev positives; CW-absent and per-query indicators |
| 330-420 `run` | per-epoch history gets `cwAbsent`; `--select absent` applies section 2.4 |
| 422-457 `parse` | `--absent-dir --absent-weight --absent-per-step 8 --absent-docs 7 --absent-tau 0.05 --select mrr|absent --mrr-band 0.010` |
| `trainlib.py:407-421` `result_json` | dev absent block (point, per language, indicators) |

Jobs, gates, budget:

| file:lines | change |
|---|---|
| `eval/training/gm730/make_jobs.py:49-84, 86-111, 121-141, 147` | route `jabs`: ENTRY train_encoder, COMMON = J's, grid of section 2.3, data set `gm738-absent-v1` (`GM738_ABSENT`), job names `gm738-jabs-*`, `MAX_MINUTES`/`ETA_LIMIT_MINUTES` of section 3 |
| `eval/training/gm730/freeze.py:52-67, 69-85` | route `jabs`: selection of 2.4 across configs, S1 and S4 gates, recorded in `final_configs.json` |
| `eval/training/gm730/budget.py:30-60, 78-100` | `gm738-` prefix, its own ledger and caps ($7.50, $9.00), month total printed |
| `eval/training/gm730/register_arms.py:139-153` | arm `gm738-jabs-int8-structured` (unchanged code, new name) |

Measurement:

| file:lines | change |
|---|---|
| `eval/embedding/q5_floor_sensitivity.py:87-100` | `fit_floor_raw`/`fit_floors` take a per-language rate (default `MAX_FALSE_ALARM`, byte-identical) |
| `eval/embedding/gm697_floor_refit.py:212-315` | `--match-base-run <base run>`: r_L from the base at shipped floors on the FIT pool, the arm's matched floors, written as a flat `{lang: floor}` JSON (`--floors-out`) |
| `eval/embedding/gm452_paired_bootstrap.py:45-47, 127-185` | `--floors matched` with `--base-floors-json/--floors-json` |
| `eval/embedding/gm461_learned_verdict.py:499-512` | none: flat floors JSON already read |
| new `eval/embedding/gm738_go_rule.py` | reads stage A and B0/B1 bootstrap JSONs and the name rates; prints each clause; exit 0 go, 1 no-go |

### Behaviours the tests must pin

1. No `--absent-dir` (or lambda 0): `train_step` loss and gradients, and
   `result.json` bytes, equal today's on the CPU fixture (J path unchanged).
2. Absent sampling uses its own generator: positive batches and hard
   negatives are identical with and without absent rows.
3. L3: only same-language (absent, positive) pairs; no pair -> term 0; value
   equals a hand computation on a 2 x 2 example; the gradient lowers `s_abs`
   and raises `s_pos`.
4. `s_abs` reads only the row's own candidates, never other rows' documents.
5. Dev CW-absent: floor at 3% of right-top dev positives per language; max
   over the absent row's own repo only; equals a hand-computed fixture.
6. Selection: the MRR band excludes a lower-absent epoch below it; ties
   resolved as stated; `abs-l0` uses best-MRR.
7. `absent.py`: no donor from Y itself; split respected; at most one query
   per (donor target, Y); tier counts; same output for the same seed.
8. Absent verdicts: a row with any `answers`/`partial`, or any unjudged
   candidate, is dropped.
9. Leak guard: a planted eval absent text (verbatim, and a paraphrase above
   0.85 cosine) is dropped from the absent rows.
10. `budget.py`: `gm738-*` ledger excludes `gm730-*` runs; refusal at the cap.
11. Matched floors: matching the base to itself returns the shipped floors
    (within 0.01); the default rate path is byte-identical to today.
12. `gm738_go_rule.py`: each clause flips on a planted bootstrap JSON.

Controls (reverts that must make a test fail): 1, 2, 3 (mask), 4, 6 (band), 8,
10, 11.

## 6. Must confirm

| id | what | when |
|---|---|---|
| M1 | Cost Explorer month-to-date GPU spend vs the $13.77 ledger; room under the $50 switch | before the first job |
| M2 | False-absent rate: a fresh agent reads Y's code (grep, structural tools) for 100 judged absent rows (50 hard, 50 random, seed 738); Wilson CI; S0 | after the judge, before GPU |
| M3 | Judge size: pilot 10 packs, tokens from the CLI `usage` fields, extrapolated to ~345 packs (6,900 rows / 20) | before the full judge |
| M4 | Absent-concept leak check: distribution and drop share at 0.85; > 5% dropped -> owner | data build |
| M5 | Dev absent supply: >= 150 per language after judging; python (more-itertools) and typescript (ky) each have one dev repo | data build |
| M6 | C-J0: `abs-l0` reproduces J's epoch-1 dev MRR 0.5448 +- 0.003 on GPU | grid |
| M7 | Today's stack unchanged since GM-452 (shipped floors .57/.59/.57/.53 in `core/src/mcp/similarity.rs:290-301`, checked; L6 sha and F4 beta 40 to recheck) | before stage B |
| M8 | J's L6 scores are lost (GM-452 caveat c): stage B re-scores J' (and J if B0 needs it), ~92 min CPU each | stage B |
| M9 | The owner's D4 choice is recorded before any GPU job (pre-registration) | before the grid |
| M10 | Memory: +56 docs per step on A10G with checkpointing (J's alpha 0.5 steps of 971 docs fit in ~13 GB) | CPU dry run |

## 7. Risks

- The absent term may trade positives for absent: stage A's +3 pt bound on
  CW positives and the dev MRR band are there to catch it.
- Transplants are not eval-shaped (section 1, risk b); a dev gain may not
  carry to eval. S4 then stage A will show it before stage B costs CPU.
- Hard max in `s_abs` sees only the 7 sampled candidates; another node of Y
  can rise during training. The dev metric uses all repo nodes, so this
  shows up as a gap between train loss and dev CW-absent; re-mining per epoch
  is the follow-up, not in this design.

## 8. Decisions for the owner

- **D1 data source:** A mined transplants (Recommended) / B generated
  in-domain / C both.
- **D2 loss:** L3 in-batch pairwise (Recommended) / L1 fixed-floor hinge /
  L2 two-sided / L4 null column.
- **D3 budget:** separate GM-738 ledger, cap $7.50, hard stop $9.00
  (Recommended) / route under GM-730 with its total raised to $25.
- **D4 go rule:** stage A then D3 at matched false alarm, D3 as-is reported
  (Recommended) / stage A then D3 as-is / stage A alone.

## 9. Probes (this slice)

Scripts and outputs in the session scratchpad (`gm738/probe.py`,
`gm738/probe.out`); scratch, may be gone.

1. Transplant hardness: `probe.py` over `g-mesh-data/gm456/v0.4-full/mine/work/runs/jina-v2-base-code-int8-structured/*/{vectors,query_vectors}.bin`
   and `g-mesh-eval-data/v2/work/runs/jina-v2-base-code-int8-structured/*/rankings.jsonl`.
   `real 2.57 user 4.86`, load average 15.7.
2. Matched floors: `gm697_floor_refit.load` and `q5_floor_sensitivity.fit_floors`
   on the base and J v2 runs, `shipped_floor_rates.fit_floor(scores, r_L)`.
   Reproduces the D6 floors of GM-452 section 3 (base .51/.47/.57/.46, J
   .49/.52/.53/.48). `real 1.42 user 1.18`.

Code facts were read by grep and line ranges (Python scripts and docs; g-mesh
not used, as the brief allows for this slice).
