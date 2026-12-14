# GM-761 round 2: a CRE fine-tune that keeps name lookup (design)

Task: GM-761. Diagnosis: `docs/results/gm-761-cre-d6-diagnosis.md` (outcome
**D-Fm**), tables `docs/results/gm-761-diag-tables.md`, diagnosis design
`docs/design/GM-761-cre-d6-diagnosis.md` (sections 4, 5, 8, 10 are referred to
as "diag design N"). Recipe, data and GPU path: `docs/design/GM-737-cre-finetune.md`
and `docs/results/gm-737-cre-finetune.md`. Line numbers are of this worktree at
`d226a0eb`.

Owner decisions this design starts from, verbatim:
- D-Fm branch: "Сразу дообучение (Recommended)".
- GPU cap: "$8 / $9.50 + Go $3 / $4 (Recommended)".

No GPU, training or TEST number is produced by this slice.

## 0. Summary

- **What failed.** Out-of-fold on FIT, CRE-ft (arm F) fails **R3** (name
  queries: share of positives shown with a wrong confident top; upper bound
  +4.6 points vs bound +2.0) and **pooled R5** (name misled, upper +2.3 vs
  +2.0). No floor choice fixes R3 (it stays +4.4 to +5.0 under every floor
  tried). R3's CW-pos delta is mostly the **ranking term** (+2.0 of the
  pooled NAME split), i.e. wrong tops, not verdicts. Base CRE beats F on NAME
  top-1 for go (+16.2) and rust (+11.5), CIs exclude 0: the GM-737 fine-tune
  lost name lookup there. C5 is now confirmed: **0 of 20,600 GM-456 training
  queries are name-shaped** (field `shape`: 15,954 `sentence`, 7,844
  `phrase`; probe 1).
- **Recipe (D1): add mechanical name queries to training, and grid the
  training form: full fine-tune vs LoRA, both with names.** Names attack the
  cause (no name signal, so full fine-tuning moved the name geometry freely);
  LoRA is the second, cheaper forgetting guard. Grid of 2 + final + shuffled
  control, as GM-737.
- **Name rows (D2):** built structurally from the 24 GM-456 repos with the
  exact rule eval v2 used for its name queries (`export_mechanical.py`):
  bare declaration name, every node carrying that name is a positive,
  mechanical hard negatives (nodes that mention the name but do not carry it,
  and nodes whose names share an identifier part). No model and no judge
  writes or labels them. Train 1,000 per language (go: all of ~1,058), dev
  all of the dev repos' supply up to 150 per language. Leak guard against
  every eval v2 query text, name and NL, TEST and FIT alike.
- **Dev selection:** among epochs >= 1 whose NL dev MRR is within 0.010 of
  CRE-ft's 0.5636, the highest name dev MRR (the GM-738 `--select absent`
  pattern). Stop before the final if no config reaches it, or if the selection
  does not beat base CRE's name dev MRR.
- **FIT gates** (before the single TEST run): D6 R1-R5 in-sample (refit
  floors, rule 3.5) **and** out-of-fold for the candidate with both CEs (l6,
  qat); NL r@10 vs CRE-ft (pooled lower bound >= -1.0 point, each language
  point >= -2.0); NAME top-1 recovery for go and rust (lower bound > 0 and
  point >= half the base-vs-F gap); diag controls D1-D7.
- **int8:** GM-737 Q0/Q1 unchanged (R1 alpha sweep, gate on the frozen parity
  sample); conditional QAT by the GM-737 rule.
- **GPU:** ~$2.6-2.8 expected (2.8-3.1 instance hours, g5.2xlarge spot at
  the GM-737 rate), budget.py worst case ~$7.1 without QAT, inside the
  approved $8.00 / $9.50. December so far $4.77.
- **Ship path:** new int8 pins in `variant.rs`, `CRE_FLOORS` from the rule
  3.5 refit on all of FIT, `CRE_L6_BETA` / `CRE_QAT_BETA` from FIT, the
  Python mirrors; only after the TEST run passes.

## 1. Facts this design builds on

| fact | value | source |
|---|---|---|
| FIT gates of F | in-sample R3 +4.6 FAIL, R5 pooled +2.0 FAIL; out-of-fold R3 +4.6, R5 pooled +2.3 FAIL; R1, R2, per-language R5 pass | results doc, gates table |
| NAME/pooled F vs J40 | top-1 -2.2 [-5.1, +0.7]; CW pos +1.5 [-1.5, +4.6]; rank term +2.0 [-0.6, +4.7]; verdict term -0.5 | results doc |
| Forgetting | B vs F NAME top-1: go +16.2 [+8.3, +25.0], rust +11.5 [+5.7, +17.5]; B worse than F on NL top-1 in every language (go -15.1 ... typescript -8.7) | results doc |
| Arms that pass R3 on FIT | J20 -1.6, B -1.8 (in-sample) | results doc |
| GM-456 training queries | 23,798 rows (train 20,600, dev 3,198); `shape` sentence 15,954 / phrase 7,844; 0 train rows of <= 2 identifier tokens; train languages rust 8,620, python 4,342, typescript 4,030, go 3,608 | probe 1 (this slice, `gm456/v0.4-full/queries.jsonl`) |
| eval v2 name queries | 1,779 rows, `shape` name, by `export_mechanical.py` (seed 398): 879 positives (bare declaration name; kinds Function/Type/Variable, embeddable, non-test, name length >= 4, name carried by <= 3 embeddable nodes, all of them expected) and 900 absent | probe 2; `eval/embedding/export_mechanical.py:61-140` |
| GM-456 node rows | carry `kind`, `name`, `qualifiedName`, `filePath`, `signature`, `docComment`, `key` (same fields `export_mechanical` reads); every candidate key below has a training text (37,307 texts in `gm730/windows/{train,dev}/texts.jsonl`) | probe 3 |
| Name supply under the eval rule | train: go 1,058, python 2,431, rust 4,084, typescript 1,991; dev: go 362, python 252, rust 466, typescript 109 | probe 3 |
| CRE Linear modules (C6) | `NomicBertAttention.Wqkv` (fused q/k/v), `out_proj`; `NomicBertGatedMLP.fc11`, `fc12`, `fc2` (the 60 MatMuls of GM-737's s7 recipe = 12 x these 5); the pooler (`dense`) is not loaded (`add_pooling_layer=False`) | `modeling_hf_nomic_bert.py:466-469, 746-748, 972` in the pinned snapshot `3c4b6080…` |
| LoRA today | `load_model` wraps with peft `LoraConfig(r, 2r, dropout 0, targets)` (`train_encoder.py:143-152`); `parse` refuses `--mode lora` for non-jina (`:1040-1041`); `export_final` merges (`:585-586`) before `save_weights` for cre (`:589`), so a merged LoRA model saves and exports as a plain NomicBert | code |
| J's LoRA vs full | dev MRR LoRA r16 a0 0.5413 vs full lr1e-5 a0 0.5448; 2,137 s vs 1,697 s training (1.26x); LoRA lr 2e-4 | GM-737 design section 1; `make_jobs.py:145-146` |
| GM-737 grid | full lr1e-5 dev MRR 0.56357 (selected, epoch 1), lr2e-5 0.56305; epoch 0 (base) 0.45697 | GM-737 results |
| GM-737 GPU | grid 0.9767 h $0.8993; final 1.3492 h $1.2421 (g5.2xlarge spot us-west-2c); grid 1.283 s/step, 1,288 steps per config; final 1.284 s/step, shuffled 0.955 s/step; grid 58.6 min, final 80.9 min actual | `gpu-runs/gm737-*/cost.json`; GM-737 results M13 |
| December ledger (pulled `cost.json`) | gm738 2.3895 + gm737 grid 0.8993 + gm737 final 1.2421 + gm763 teacher screen 0.2417 = **$4.7726** | `.data/g-mesh/g-mesh-data/gpu-runs/*/cost.json` (read this slice) |
| int8 of CRE-ft | Q1 alpha 0.7 s7: median 0.99563, p1 0.98698, 139,242,905 B; laptop C-P2 0.56298 >= 0.54738 | GM-737 results |
| CRE ship constants | `CRE` spec `onnx_size`/`onnx_sha256` (`variant.rs:93-112`), `CRE_FLOORS` 0.38/0.50/0.44/0.48 (`:142-143`), `CRE_L6_BETA` 40 (`:147`), `CRE_QAT_BETA` 10 (`:150`); `RerankVariant::DEFAULT` is L6 | `core/src/embedding/variant.rs`, `rerank.rs:120-124` |

## 2. Recipe (D1)

The cause to fix: name lookup was lost in go and rust, with no name-shaped
query in the training set. The fine-tune was free to move name vectors
anywhere that helped NL. NL ranking must not fall (F beats jina on NL top-1
by 4-15 points; B is 6-15 points below F).

| option | what it does | benefit | risk |
|---|---|---|---|
| a. Names only: GM-737's frozen full fine-tune + name rows | trains names directly | smallest code change; supervises exactly what R3 measures | if forgetting also comes from full-model drift, names may not be enough; one lr |
| b. LoRA only, GM-737 data | fewer trainable params, base largely kept | classic forgetting guard (D-X branch of diag design 4) | still no name signal; on J, LoRA lost 0.0035 dev MRR to full; may keep less of F's NL gain |
| c. Regularised full fine-tune (L2-SP to base weights, or KL to base CRE's scores on name windows) | pulls weights / name ranking toward base | keeps base's name behaviour | new loss code and a new hyperparameter; base is only a partial name teacher (base fails R3 out-of-fold, +3.3); a KL is shift-invariant, so it cannot fix verdicts either |
| **d. Names in both grid configs; grid = full (lr 1e-5) vs LoRA r16 (lr 2e-4) (Recommended)** | a + b as the two grid points | the data fix is present in both, so either config can win on it; the grid tests whether the extra forgetting guard pays; same 2-config shape and cost class as GM-737 | the grid cannot attribute a win to names vs LoRA (no names-free arm); LoRA on NomicBert is new code (C6, peft on custom remote code) |
| e. d plus GM-738's absent term | also calibrates scores for absent queries | - | D-S (separability) did not fire; R4 is not a gate; more knobs, more cost |

Chosen: **d**. Attribution is not needed to ship; a candidate that passes the
FIT gates is. Option c is held in reserve: if both configs fail G3 (name
recovery), the next step is an owner question, not an automatic third round.

Frozen settings otherwise as GM-737 (`J_FROZEN` with `--model cre`): InfoNCE
tau 0.05, gold + 7 hard negatives + in-batch, 32 queries x 8 docs, 2 epochs,
best epoch per section 4, AdamW, 5% warmup, linear decay, bf16 autocast,
`--grad-checkpoint`, max len 64 / 256, CLS pooling, query prefix on every
query (name rows included), **seed 730**, alpha 0. LoRA: rank 16,
`lora_alpha` 32, no dropout, targets `Wqkv,out_proj,fc11,fc12,fc2`
(embeddings, LayerNorms frozen), lr 2e-4 (J's LoRA lr).

## 3. Name rows (D2)

### Source and rule

`eval/training/gm761/names.py` (new), structural only, seed 761:

1. Per GM-456 repo (`gm456/v0.4-full/nodes/<repo>.jsonl`), candidates by the
   exact predicate of `export_mechanical.main` (`:68-90`): kind in
   Function/Type/Variable, `embeddable(docComment, signature)`, not
   `TEST_PATH`/`TEST_QNAME`, name length >= 4, identifier regex, name carried
   by <= 3 embeddable nodes; one row per name. The predicate is imported
   (moved into a shared function in `export_mechanical.py`, behaviour
   unchanged), not copied, so the training rows have eval's shape by
   construction.
2. Row: `text` = the bare name; `positives` = keys of every embeddable node
   carrying that name; `target` = the sampled node; `language`, `repo`,
   `split` = the repo's GM-456 split (train or dev repos; never mixed).
3. Hard negatives (up to 7, the GM-456 count), mechanical, never a node
   carrying the name: (a) nodes of the same repo whose structured text
   contains the name as a whole word (callers, users, re-exports) ranked by
   BM25 of the name over structured texts; (b) nodes whose own name shares
   an identifier part with the query (split on `_`, case changes, digits),
   ranked by shared-part count. Interleaved a, b, a, b...; seeded tie order.
   These are the confusers that make a name query show a wrong top.
4. Counts: train **up to 1,000 per language** (go takes all survivors of
   ~1,058, the others are sampled, seed 761), dev **up to 150 per language**
   (typescript has 109). About 4,000 train rows: ~16% of the training queries,
   close to eval v2's share of name positives among positives.
5. Output `$GMESH_DATA/gm761/names-v1/{train,dev}.jsonl` + `manifest.json`
   (sha256 per file, counts, drop counts, seed, the predicate's source sha),
   in the GM-456 queries schema (`id`, `split`, `repo`, `language`, `target`,
   `text`, `positives`, `answersAlso` = [], `negatives` = [{key}], `shape` =
   "name"), so `gm436/data.load_queries`-style readers work.

### Leakage rules (GM-738's guard, adapted to names)

TEST and FIT are two halves of the same eval v2 query files; the guard reads
**all** eval queries and never looks at the half, so it cannot leak the
split either.

| check | rule | how |
|---|---|---|
| repos | GM-456's 24 repos are disjoint from the 6 eval corpora | leak guard check 1 (unchanged, `leak_guard.repo_identity`) |
| exact name | drop a row whose name, case-folded and split into identifier parts, equals any eval v2 query text split the same way (mechanical positive and absent, and NL) | new, `names.py` |
| near name | drop a row whose identifier-part Jaccard with any eval v2 name query is >= `QUERY_JACCARD` 0.4 (`leak_guard.py:66`) | `leak_guard.nearest_jaccard` on part lists |
| embedding closeness | drop a row with jina int8 cosine >= `COSINE` 0.90 (`:67`) to any eval v2 query | `leak_guard.nearest_cosine` (check 5) |
| code | positives and negatives through `leak_guard.code_hits` (checks 2-3, exact and shingle near-duplicates of eval spans) | `leak_guard.py:430` |
| generator | none: no model writes or labels a row | - |
| dev vs train | dev rows from dev repos only, train rows from train repos only | `names.py` |

The build prints drop counts per check and language. If drops leave go with
fewer than 700 train rows or drop more than 20% of any language, the build
stops for the owner (must-confirm M3); the count is not topped up by
loosening a check.

## 4. Training changes and stop rules

- `Data` loads `--names-dir` (manifest sha256 checked, like `load_absent`):
  train name rows join `train_q` (prefixed); the multi-positive mask already
  exists (`batch_columns` reads `positives`, `train_encoder.py:312-330`). Dev
  name rows are kept apart in `names_dev`; NL dev MRR stays on the 3,198 NL
  dev queries, comparable with CRE-ft's 0.5636 and J's 0.5448.
- `dev_eval` adds `nameMrr` (and `nameTop1`) of `names_dev` over the dev
  nodes of the row's own repo (eval ranks names within one corpus);
  recorded per epoch in `history`.
- **Selection `--select name`** (new rule in `trainlib.select_epoch`): among
  epochs >= 1 with NL MRR >= `--mrr-ref` - `--mrr-band` (ref 0.56357,
  CRE-ft's dev MRR, band 0.010), the highest `nameMrr`, ties to the higher
  MRR, then the earlier epoch; with a fixed ref the choice is online (as
  `absent`). Across the grid, `freeze.py` picks the config by the same rule.
- Shuffled control: positives deranged in NL **and** name rows (the name rows
  go through the same `shuffle_pairs`).

Stop rules (GM-737's, with these changes):

- **S0 (laptop, before any GPU):** GM-737's C-R1, C-R2, C-0 (C-0 must equal
  0.45697 +- 0.001) plus **C-0n**: laptop CPU name dev MRR of base CRE and
  **C-Fn**: of CRE-ft on `names_dev`. Informational expectation: C-Fn < C-0n
  (dev shows the forgetting); if not, the run continues and the result notes
  that dev names do not reproduce the v2 finding. **C-L (LoRA):** peft wraps
  the pinned NomicBert with the five targets, 60 LoRA pairs created,
  a merged zero-step model's CLS vectors equal the unwrapped model's (cosine
  distance <= 1e-6 on 100 texts), and grad checkpointing gives a non-zero
  gradient to every adapter on one CPU step.
- **S1 base replica:** both configs' epoch-0 NL dev MRR = C-0 +- 0.003.
- **S4 dev gate (before the final):** the selection exists (some epoch >= 1
  of some config has NL dev MRR >= 0.5536) **and** its `nameMrr` > C-0n
  (no name forgetting vs base on dev). Else no final job: report "no config
  keeps NL and recovers names on dev".
- S2 probe, S3 money (GM-761 ledger, month rule $45), S5 shuffled (dev and
  FIT-only stack top-1, below), S6 launcher incident, S7 quant chain: as
  GM-737.

## 5. GPU budget (from the ledger, not memory)

Rate: GM-737's `cost.json` per hour, $0.8993 / 0.9767 h = $0.9208 (grid),
$1.2421 / 1.3492 h = $0.9206 (final), i.e. the $0.9103/h spot price plus EBS.
Name rows add ~4,000 / 20,600 = **x1.194** steps; LoRA costs **x1.259** per
step (J's measured ratio).

| job | arithmetic | estimate |
|---|---|---|
| grid | full: 27.4 min x 1.194 = 32.8 min; LoRA: 32.8 x 1.259 = 41.3 min; non-training as GM-737 (58.6 - 54.9 = 3.7 min) + name dev evals (~1 min) | ~79 min, 1.32 h, **~$1.21** |
| final | GM-737 final 80.9 min = training 48.1 (1,288 x 1.284 s + 1,288 x 0.955 s) + 32.8 other. Full winner: 48.1 x 1.194 + 32.8 = 90.2 min; LoRA winner: 48.1 x 1.194 x 1.259 + 32.8 = 105.1 min | 1.50-1.75 h, **$1.38-1.61** |
| QAT (conditional, GM-737 rule) | GM-737 design estimate ~45 min | ~$0.7, only if Q1 and Q2 miss |
| **round** | | **$2.59-2.82** (2.8-3.1 h) without QAT |

`make_jobs` limits (about 2.3x the estimate, as GM-737's 2x plus the LoRA
uncertainty): `cre2-grid` max 180 / ETA limit 160 min, `cre2-final` 230 /
200, `cre2-qat` 90 / 82 (unchanged). budget.py worst cases at $0.92/h with
the GM-737 boot/EBS allowance (its grid: 140 min -> $2.56, i.e. +27 min):
grid (180 + 27) / 60 x 0.92 = **$3.17**, final (230 + 27) / 60 x 0.92 =
**$3.94**, total **$7.11** <= cap $8.00; QAT's $1.78 is checked against the
pulled spend at its launch (~$2.7 + $1.78 < $8.00). The code slice runs
`budget.py` on the generated TOMLs; its numbers replace these.

Ledger: `gm761` (route `cre2`), cap **$8.00**, hard stop **$9.50**; a second
ledger entry `gm761go` (cap $3.00, hard stop $4.00) is reserved for the Go
specialist and gets jobs only through its own design. Month: $4.77 pulled +
$7.11 worst + $1.78 QAT worst = $13.66 of the $45 rule.

## 6. int8 (Q chain) and the shuffled control

Unchanged from GM-737 section 5: Q0 on the instance (signal only), **Q1** on
the laptop (`gm736/recipe.py --sweep 0.3,...,0.7 --weights s7`, export at the
best alpha, gate on the frozen parity sample: median >= 0.99, p1 >= 0.9290,
size <= 161,895,621 B, Q-F graph check; laptop C-P2), Q1b if the best alpha is
the 0.7 edge (GM-737 skipped it on a Q1 pass; here it runs whenever the best
alpha is 0.7, as the table says), Q2, conditional QAT, Q4 stop. A merged LoRA
model has the same graph (the 60 MatMuls and 2 Gathers), so the recipe and
the Q-F check apply unchanged. The shuffled control uses the winner's alpha.
S5 on v2 is restricted to FIT rows (section 7): the control's FIT stack
top-1 must not beat base CRE's (paired lower bound <= 0).

## 7. FIT gates (all must pass before the TEST run)

New arms in `gm761_d6_diag.py`: **N** = candidate int8, CE l6, beta tuned on
FIT (`LV.tune_beta_on_fit`), floors = rule 3.5 refit on all of FIT starting
from `name_fit(N, "fit")`; **Nq** = same with the qat CE. Run together with
J40, F, B (B is needed for G3; Fq and J20 optional), seed 761, 10,000
resamples. Nothing here reads a held-out row (D1 stays).

| id | gate | pass |
|---|---|---|
| G0 | controls D1-D7 of the diag script, D6 extended with "N vs F" and "Nq vs N" | all pass |
| G1 | D6 cells (`gates()`: R1, R3, R5 pooled on the upper bound; R2/R5 per language on the point) for **N-refit-insample, N-oof, Nq-refit-insample, Nq-oof** vs J40 | every cell of all four passes |
| G2 | NL ranking kept: stack r@10 on FIT, N vs F, paired | pooled lower bound >= -1.0 point and every language's point >= -2.0 points |
| G3 | name recovery: NAME stack top-1 on FIT, N vs F, for go and rust | lower bound > 0 **and** point >= 0.5 x (B - F point of the same run) |
| G4 | S5: shuffled control int8 vs base CRE int8, FIT stack top-1 | lower bound <= 0 |

Notes:
- G1 on both CEs: L6 is the default CE, but `qat` ships with a CRE beta too
  (`rerank.rs:107`), and GM-759's qat arm failed D6 the same way.
- G3's bar is read from the same run (`pairs_B_vs_F`), never typed: with the
  diagnosis numbers it is about +8.1 (go) and +5.8 (rust).
- What G1 asks of R3 in plain numbers: F's NAME CW-pos delta is +1.5 with
  a ~3.1-point half-width; to bring the upper bound under +2.0 the point must
  be around -1.1, about 2.6 points below F's. J20 (-1.6) and B (-1.8) reach
  that on FIT; F does not.
- G2 uses the stack, not embedding-only r@10, because the product ranks by
  the blend; embedding-only top-1 (`emb1`) is reported.

Outcomes, pre-registered:
- **All pass:** TEST run (section 8).
- **Only go cells fail** (G1 go R2/R5 or G3 go), every other gate passes:
  D-G of diag design 4 fires: Go specialist under the approved $3 / $4,
  separate design. No TEST run for this candidate alone.
- **Anything else fails:** report; owner question (option c of section 2, or
  stop). No re-tuning of floors, beta or epoch on the failing numbers.

## 8. TEST, exactly once

Diag design section 9 unchanged in form: `gm461_learned_verdict.py ...
--floors-json <N refit floors> --beta <N beta> --per-query-out` for the l6
and qat arms, then `gm452_paired_bootstrap.py --base-stack pq_jina_b40.jsonl
--stack pq_cre.jsonl --seed 759 --resamples 10000`, same R1-R5 bounds.
Proposed for the same single step (owner question O1): the GM-737 G-A report
(D9 vs jina int8, Q1-Q5, on all of v2) for the new int8, since the shipped
model would no longer be the one that passed D9. One run; if it fails, it is
reported, not iterated.

## 9. Shipping path (only after section 8 passes)

| file | change |
|---|---|
| `core/src/embedding/variant.rs:90-112` | `CRE` spec: `onnx_size`, `onnx_sha256` of the new int8 (computed from the file); doc comment names the round's recipe without ticket history; tokenizer unchanged (base CRE's, sha `91f1def9…`, read back) |
| `variant.rs:140-150` | `CRE_FLOORS` = N's rule 3.5 refit on all of FIT (`floors_refit.json`), `default` = the lowest of the four (the struct's documented rule); `CRE_L6_BETA` = N's FIT beta, `CRE_QAT_BETA` = Nq's |
| `core/src/mcp/similarity.rs:800-812` | the pinned-floors test values |
| `variant.rs` tests 330-415 | unchanged unless they pin the size (they use `CRE.onnx_size`) |
| `eval/embedding/rerank_eval.py:127-134` | `SHIPPED_CE` betas `cre` |
| `eval/embedding/test_gm452_arms.py:1152` | pinned l6 betas |
| `eval/embedding/variants.toml` | the candidate's rows (written by `register_arms`) |
| `docs/adr/` (ADR 0045 note) | how CRE floors are fitted (stack pool, rule 3.5 on FIT) |

The publish step (HF upload, `revision`) stays as GM-759 left it
(`UNPUBLISHED`).

## 10. Edit map (code slices)

Training side (code slice T):

| file:lines | function | change |
|---|---|---|
| `eval/training/gm761/names.py` | new | section 3: build, guard, manifest; `--dry` prints supply and drop counts |
| `eval/embedding/export_mechanical.py:68-90` | `main` | move the candidate predicate into `mechanical_candidates(rows)`; `main` calls it (output byte-identical, pinned by a test) |
| `eval/training/gm730/train_encoder.py:1-100` | docstring | `--names-dir`, `--select name`, LoRA for cre |
| `:143-152` | `load_model` | unchanged code; cre LoRA passes `--lora-targets Wqkv,out_proj,fc11,fc12,fc2` from the job |
| `:205-241` | `Data.__init__` | `if a.names_dir: self.load_names(a)` after the prefix step (rows prefixed there) |
| new after `:277` | `Data.load_names` | manifest sha256 check; train rows appended to `train_q` (text check as `noGoldText`); dev rows to `names_dev`; `names_info` |
| `:438-448` | `dev_eval` | with `names_dev`: embed name rows, rank within own repo's dev nodes, return `nameMrr`, `nameTop1` |
| `:885-930` | `run` epoch loop / selection | history gets `nameMrr`/`nameTop1`; `--select name` handled like `absent` (online with fixed ref, `mrrParams` fallback) |
| `:979-1049` | `parse` | `--names-dir`; `--select name` needs it and `--mrr-ref`; **`:1040-1041`**: allow `--mode lora` for `cre` when `--lora-targets` is given explicitly and is a subset of the five NomicBert names (the jina default names match nothing in NomicBert) |
| `eval/training/gm730/trainlib.py:493-512` | `select_epoch` | rule `name`: eligibility by MRR band, max `nameMrr` |
| `eval/training/gm730/make_jobs.py:66-78` | `MAX_MINUTES`, `ETA_LIMIT_MINUTES` | `cre2-grid` 180/160, `cre2-final` 230/200, `cre2-qat` 90/82 |
| `:89-110` | `ALL_ROUTES`, `ENTRY`, `COMMON`, `CONTROL`, `SNAPSHOT`, `NO_TEACHER_ROUTES` | route `cre2` = route cre + `--names-dir $GM761_NAMES --select name --mrr-ref 0.56357 --mrr-band 0.010` |
| `:137-169` | `grid` | `cre2`: `[("full-lr1e-5-names", J_FROZEN), ("lora-r16-lr2e-4-names", ["--mode","lora","--rank","16","--lora-targets",CRE_LORA_TARGETS,"--lr","2e-4","--tau","0.05","--alpha","0"])]` |
| `:178-204` | `data_sets` | `cre2`: cre's sets + `gm761-names-v1` (`GM761_NAMES`) |
| `:209-218` | `TASK`, `prefix` | `gm761` for `cre2-*` |
| `:355-385` | `cre_qat_job` | accept a `gm761-cre2-final` init run |
| `eval/training/gm730/budget.py:58-68` | ledgers | `GM761_ROUTES = ("cre2",)`, cap 8.00 / 9.50; `gm761go` 3.00 / 4.00 (no route yet) |
| `eval/training/gm730/freeze.py:79-93, 104-126` | `s4`, `select` | route `cre2`: S4 of section 4 (needs `--base-name-mrr` C-0n); config choice by the `name` rule; S1 as cre |
| `eval/training/gm761/run_measure.sh` | new | as GM-737's: `pre` (S0 incl. C-0n, C-Fn, C-L, names manifest check), `freeze`, `quant` (Q chain), `runs` (register arm + v2 embedding runs only), `ce` (copy caches, dump/score/import new pairs for l6 and qat), `gate` (diag with N, Nq + G0-G4); bash, fail-fast, one summary file |

Eval side (code slice E):

| file:lines | function | change |
|---|---|---|
| `eval/embedding/gm761_d6_diag.py:56-65` | `RUNS`, `ARMS` | `cand` run from `--cand-run`; arms `N` (l6, beta fit, floors refit) and `Nq` (qat, beta fit, floors refit) |
| `:623-645` | `parse_args` | `--cand-run`, `--cand-l6-cache-dir`, `--cand-qat-cache-dir` |
| `:666-708` | `main` setup loop | cand caches; N/Nq floors start from `name_fit(cand, "fit")` |
| `:738-742` | D6 control | add "N vs F", "Nq vs N" |
| `:753` | refit loop | include `N`, `Nq` (refit + oof + insample views) |
| `:786-796` | outputs | `pairs_N_vs_F`; `floors_refit_N.json`, `floors_refit_Nq.json`, `beta_N.json` |
| new after `:557` | `round_gates(res)` | G0-G3 of section 7 (G4 from the shuffled arm's pair), writes `round_gate.json`, exit 0 pass / 3 go-only fail / 1 fail |
| `eval/embedding/gm700_rust_pairs.py` | none | run on copies of the caches (`rerank_cache_gm761r2_l6`, `_qat`) |

Not touched before section 8 passes: `core/`, `variant.rs`, `rerank_eval.py`.

## 11. Slices

| # | kind | content | model |
|---|---|---|---|
| 1 | code (T) | section 10 training side + `names.py` | opus (logic: selection, LoRA path) |
| 2 | code (E) | section 10 eval side | sonnet (edit map is mechanical) |
| 3 | tests | behaviours of section 12; controls chosen from them | sonnet |
| 4 | verify | fresh agent; `scripts/test-local.sh --base <release branch>` (eval-only change: Python test files only) + controls in a throwaway worktree | opus |
| 5 | measure: names build | `names.py` on the laptop, guard, drop counts, a 50-row sample read by the agent (names look like eval's; negatives do not carry the name) | sonnet |
| 6 | measure: GPU | `pre`, grid, `freeze`, final, `quant` (one background script per stage, one wakeup each) | sonnet |
| 7 | measure: FIT gate | `runs`, `ce`, `gate`; records `uptime`, `/usr/bin/time -p` | sonnet |
| 8 | measure: TEST | section 8, once (only if 7 passes) | sonnet |
| 9-11 | code / tests / verify | section 9 ship path (only if 8 passes) | sonnet / sonnet / opus |

Mac wall time for slice 7 (estimate): v2 embedding runs of one int8 arm on
six corpora (GM-737's eval stage ran them; time not recorded there); CE
scoring of new pairs for two CEs, each up to the diagnosis's 102,924 pairs
(~81 min at load 200-680) if the candidate's windows overlap F's little;
diag ~5 min. **~2-4 h** depending on load.

## 12. Behaviours the tests slice must pin

1. `names.py`: the predicate equals `export_mechanical`'s on a toy snapshot
   (same rows selected); `export_mechanical` output is byte-identical after
   the refactor (golden on a toy sqlite).
2. No negative carries the query's name; every node carrying it is a
   positive; dev rows only from dev repos.
3. Leak guard: a planted row equal to an eval name (case and `_`/camel
   variants) is dropped; one at part-Jaccard 0.5 is dropped; a far name kept.
4. `select_epoch(..., "name")`: band eligibility, max `nameMrr`, ties, `None`
   when nothing is eligible; epoch 0 never selected.
5. `Data.load_names`: manifest mismatch raises; train rows prefixed and
   appended; dev rows not in `train_q`; NL dev set unchanged (row count and
   ids).
6. `parse`: `--mode lora --model cre` without explicit targets errors; with
   a non-NomicBert target errors; with the five names passes.
7. LoRA on cre (tiny random NomicBert config or the C-L check on CPU):
   adapters on all five module kinds; merged export equals the wrapped
   forward.
8. `make_jobs`/`budget`: `cre2` TOMLs have the grid of section 10 and land in
   ledger `gm761`; budget refuses past $8.00.
9. Diag: N/Nq arms build on a toy; `round_gates` exit codes for pass,
   go-only fail, other fail; G3 reads B - F from the run.
10. TEST guard D1 still raises with the new arms.

## 13. Must confirm

| id | must confirm | when |
|---|---|---|
| M1 | Rust applies CRE's query prefix to name queries the same way the v2 harness does (`search_code` and the `find_definition` semantic rung); training prefixes names to match | slice 1 |
| M2 | `gm703/measure.sh` (or the `runs` stage) prints no metric over held-out rows; if it does, call only the embedding-run step | slice 1 |
| M3 | name drop counts per check and language (stop rule of section 3) | slice 5 |
| M4 | peft wraps NomicBert's remote-code modules (C-L in S0) | slice 6 `pre` |
| M5 | C-Fn < C-0n on dev (forgetting visible on dev); reported either way | slice 6 `pre` |
| M6 | the `cre2` probe's s/step against section 5 (x1.194, x1.259) | slice 6 |

## 14. Risks

- R3 may need more than name recovery: its CI is wide (n of FIT name
  positives ~440); a real 1-2 point improvement can still fail the upper
  bound. That is why the gate is pre-registered and not relaxed.
- Name rows could lower NL ranking (capacity shared): G2 and the S4 MRR band
  catch it.
- Mechanical negatives are lexical; they may teach "exact string beats
  semantics" too hard for NL queries that contain identifiers. G2 again.
- LoRA on remote code is new; C-L stops it on the laptop before any spend.

## 15. Owner questions

- **O1. What the single TEST run includes.** The retrained model replaces
  the one that passed D9 (the embedder-alone gate against jina: recall, MRR,
  false alarms) in GM-737. Option A (Recommended): run D6 and D9 together in
  the one TEST step. Benefit: the shipped model has passed every gate its
  predecessor passed. Risk: D9 reads the whole v2 set once more, and a D9
  failure blocks a model that passes D6. Option B: D6 only. Benefit: exactly
  the gate that failed, nothing more. Risk: a new model ships without D9 on
  its own weights.
- **O2. If both configs fail on name recovery (G3).** Option A
  (Recommended): stop and report, then decide between a regularised
  fine-tune (option c) and the Go specialist with the numbers in hand.
  Benefit: no spend on a third guess. Risk: one more round trip. Option B:
  pre-approve option c as an automatic third GPU round inside the $8 cap.
  Benefit: faster. Risk: ~$2.5 spent on a recipe with a weaker basis.

## 16. Code facts relied on (and how they were found)

- `CRE_FLOORS` references: g-mesh `find_references` (main checkout index,
  code unchanged on this branch) -> `mcp::similarity::floor` and
  `core/src/mcp/similarity.rs` (file-level, the test at 805-809); complete
  (`hasMore` false). The diag script reads it textually (`cre_floors`,
  `gm761_d6_diag.py:86`).
- `select_epoch` callers: g-mesh `find_callers` returned no rows with
  `semanticTier: absent` for Python (module-attribute calls `L.select_epoch`
  have no edge), so grep: `train_encoder.py:899, 922, 925`,
  `test_gm738_select.py:56-76`, `test_gm738_train.py:347`.
- `batch_columns`: g-mesh `find_callers` reported two same-named
  declarations (`gm730/train_encoder.py:311`, `gm436/data.py:34`); the one
  used is `train_encoder.batch_columns`, called in `train_step` (`:340`,
  read).
- CRE beta mirrors (grep, single known symbols): `rerank.rs:36, 107, 120`,
  `rerank_eval.py:127-134`, `test_gm452_arms.py:1152`.
- NomicBert module names: grep of the pinned snapshot's
  `modeling_hf_nomic_bert.py`.
- Probes 1-3 (training query shapes, eval name queries, name supply): short
  Python reads of `gm456/v0.4-full/{queries,nodes}`, `gm730/windows`,
  `eval/embedding/v2/queries/mechanical`, run in this slice.
