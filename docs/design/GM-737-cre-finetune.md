# GM-737: fine-tune CodeRankEmbed on g-mesh training data and compare with J (design)

Design slice GM-737/S1, 2026-12-02, branch `feat/GM-737-cre-finetune` off
release-4.36.0. No training code, no GPU, no eval run. Three read-only probes
(section 11), each under 5 s.

## 0. Summary

- **Question.** Does CodeRankEmbed (CRE), fine-tuned with the GM-730 J recipe on
  GM-456 data and quantised with the GM-736 recipe, beat J
  (`gm730-jina-full-int8-structured`, v2 MRR 0.501, r@10 0.733) and pass D9
  against jina int8, including Q5, at an acceptable size and latency?
- **Starting point.** CRE base: fp32 v2 MRR 0.453 / r@10 0.673; GM-736 R1 int8
  (smoothing alpha 0.7, s7) equals fp32 (0.453 / 0.670) at 139.2 MB, but the
  D9 verdict against jina int8 is `Fail(["Q5"])` (false alarm +5.7 pts, upper
  +10.1). J sits 0.048 MRR / 6.3 pts r@10 above CRE int8.
- **Recommended design (one line each):**
  - Teacher: **none (gold-only InfoNCE, alpha 0)**. J's own grid shows the
    gte-mb teacher lost in all four paired configs at about 2x the step cost
    (section 2, D1).
  - Grid: **full fine-tune, lr {1e-5, 2e-5}, J's frozen settings otherwise**,
    seed 730 so batches and hard negatives equal J's (section 3, D2).
  - Budget: **its own GM-737 ledger, cap $8.00, hard stop $9.50**, worst case
    $7.52 including the conditional QAT job, estimate $2.5-3.3; a month rule
    against the $50 kill switch (section 4, D3).
  - Quantisation: a fixed check order **R1 on the instance (early signal) ->
    R1 sweep and gate on the laptop -> R1 extended -> R2 -> a conditional QAT
    GPU job**, launched by rule without a further owner round trip (section 5,
    D4).
  - Go rule: **D9 quality candidate vs jina int8 (Q1-Q5 incl. Q5) and, vs J,
    dMRR lower > 0 and dr@10 lower >= -1.0 pt and Q5 upper <= +5 pts, plus the
    cost gates on a quiet machine** (section 6, D5).

## 1. Facts this design builds on

| fact | value | source |
|---|---|---|
| CRE model | `nomic-ai/CodeRankEmbed` @ `3c4b6080…`, `NomicBertModel`, 12 layers, 768, SwiGLU 3072, rotary, CLS pooling, uncased WordPiece, query prefix `"Represent this query for searching relevant code: "`, MIT | `docs/design/GM-703-coderankembed.md` section 2 |
| CRE custom code | `modeling_hf_nomic_bert.py` and `configuration_hf_nomic_bert.py` in the same repo (auto_map local; pinning the revision pins the code). Imports `einops` | GM-703 section 2; file grep |
| CRE layer list | `NomicBertModel.encoder.layers` (not `encoder.layer` as BERT/JinaBert); `supports_gradient_checkpointing = True` with the old `_set_gradient_checkpointing(module, value)` signature | `modeling_hf_nomic_bert.py:271, 359, 905` (grep) |
| CRE fp32 v2 | MRR 0.453, r@10 0.673; Q1-Q4 pass, Q5 +4.7 pts (upper +9.2) FAIL; own held-out false alarm go 15.5 / py 12.0 / rust 25.0 / ts 11.2 % vs jina 4.1 / 0.0 / 8.7 / 6.1 % | `docs/results/gm-703-coderankembed.md` |
| CRE int8 recipe (GM-736 R1) | smoothing alpha 0.7 (the grid edge), shipped s7 dynamic recipe; gate on the frozen parity sample (n=162, sha256 `48908b01…`): median 0.9957 >= 0.99, p1 0.9894 >= 0.9290, 139,242,905 B <= 161,895,621 B | `docs/results/gm-736-cre-int8.md` section 1; `eval/embedding/gm736/recipe.py` constants |
| CRE int8 (s7) v2 | MRR 0.453, r@10 0.670; D9 vs jina int8 `Fail(["Q5"])`, Q5 +5.7 pts, upper +10.1 | GM-736 results section 2 |
| J on v2 | MRR 0.501 [0.483, 0.520], r@10 0.733 [0.714, 0.753]; false alarm go 2.4 / py 7.4 / rust 5.8 / ts 6.6 % | GM-736 results section 3 |
| J dev (GM-456 dev, torch fp32) | epoch 0 (jina base) 0.4310; best `full-lr1e-5-a0` epoch 1 **0.54483** | `gpu-runs/gm730-jina-grid-7e52ebacef05-…/out/*/result.json` (probe 1) |
| J grid, per config (dev MRR at best epoch 1; train seconds) | full lr1e-5 a0 0.5448 (1697 s), a0.5 0.5294 (3294 s); full lr2e-5 a0 0.5416 (1698 s), a0.5 0.5244 (3295 s); LoRA r16 a0 0.5413 (2137 s), a0.5 0.5240 (4460 s); LoRA r32 a0 0.5405 (2133 s), a0.5 0.5206 (4465 s). Epoch 2 is lower than epoch 1 in all 8 | same, `train.json` (probe 1) |
| J final job | g5.xlarge, 1.3478 h, $1.0786; training 1733 s; C-P 1.1e-11; C-P2 int8 dev 0.5404 vs floor 0.5211 (CPU 432 s) | `gpu-runs/gm730-jina-final-db3a53552cfe-…` `cost.json`, `export.json` |
| GPU ledger | November `cost.json` sum $13.77 (GM-436 parity, smoke, GM-730 $12.27, GM-734 $0.51); December so far GM-738 $2.39; kill switch `gpu-training-50`, $50 per month, hours of lag | GM-738 design section 3, GM-738 results |
| Spot capacity | 2026-12-02: no g5 spot in us-east-1 (3 fleet attempts), us-west-2 g5.2xlarge worked (`--region us-west-2`) | GM-738 results |
| Tokens under the CRE tokenizer | queries with the prefix (23,798): p50 26, p99 38, max 46 (the prefix is 10 tokens with [CLS]/[SEP]); structured node texts (37,307): p50 19, p95 81, p99 174, max 5,387, 0.52% > 256 | probe 2 |
| GM-456 data status | Claude-generated queries; the GM-741 A4 pause is lifted, owner 2026-12-02, verbatim: "Да, снять паузу с обеих" | tracker handoff note on GM-737 |

## 2. Teacher choice (D1)

**Today.** GM-730 D5a gave J and R3 the gte-mb window scores of RR-T as a KL
term with alpha in {0, 0.5}. J's frozen config has alpha 0: no distillation
is in the J recipe that shipped the 0.501.

**Evidence.** The J grid is a paired test of the teacher: in each of the four
(lr, form) pairs, alpha 0.5 lost dev MRR by 0.0155 to 0.0199 at 1.94x to 2.09x
the training seconds (section 1). The KL is a softmax over one query's window,
so it is invariant to a shift of that query's scores: it can move ranking, not
the score level a floor reads, so it cannot address Q5 either (the same
argument as GM-738 section 2, option L1).

| option | benefit | risk |
|---|---|---|
| **a. Gold-only InfoNCE, alpha 0 (Recommended)** | The recipe that produced J; half the step cost; no teacher data set, no RR-T coupling; makes CRE-vs-J a like-for-like comparison of base models under one recipe | Gives up a teacher that might help CRE where it did not help jina (no evidence for that) |
| b. gte-mb window scores (RR-T, `gm730/teacher`), alpha {0, 0.5} as GM-730 D5a | Free data, already pulled and C-T checked; repeats J's full grid shape | 4/4 losses on J; doubles the grid time (worst case ~$5.7 instead of $2.6, cap must rise to ~$11) |
| c. J as teacher: KL to J's fp32 cosines over the same 30-node windows (vectors computed once on the laptop CPU) | The strongest embedder on v2 we own; transfers J's ranking | Caps the student near J, which is the model it must beat; shift-invariant like b; new data pipeline |

## 3. Training recipe and grid (D2)

Unchanged from J (`make_jobs.COMMON["jina"]`, `J_FROZEN`): InfoNCE at tau 0.05
over gold + 7 GM-456 hard negatives + in-batch docs, batch 32 queries x 8
docs, 2 epochs, best epoch by dev MRR (epoch 0 included), AdamW, 5% warmup,
linear decay, bf16 autocast, `--grad-checkpoint`, max len 64 queries / 256
docs (probe 2: both hold under the CRE tokenizer with the prefix), **seed 730**
(J's: the batches and hard negatives are then J's exactly, so CRE and J dev
results are paired by construction).

CRE-specific changes (all behind `--model cre`; the jina and gte paths stay
byte-identical):

- **Pooling: CLS** (`h[:, 0]`, L2-normalised), in training, dev, the ORT dev
  eval and C-P. The v2 row and the Rust loader use CLS.
- **Query prefix** on every query text (train, dev, absent rows if ever used),
  never on docs, exactly the v2 row's `query_prefix`.
- **Loading** through `trust_remote_code` from the pinned snapshot, offline,
  `add_pooling_layer=False`, fp32, after the custom-code sha256 check
  (`gm703/export_coderankembed.verify_custom_code`).
- **Gradient checkpointing** through `encoder_layers()`, which must return
  `encoder.layers` for NomicBert. The per-instance forward override is kept
  (not transformers' `gradient_checkpointing_enable`, for the same old-signature
  reason as jina).
- **Rotary:** training runs the model's own cache growth; the export
  pre-builds 2048 positions (`gm703 prebuild_rotary`), as GM-703.

| option | benefit | risk |
|---|---|---|
| **a. Full, lr {1e-5, 2e-5}, alpha 0: 2 configs (Recommended)** | The two best J configs; ~60 min of training; LoRA was slower and worse on J | One lr may be off for CRE (it was pre-trained contrastively with its own settings); 2 points is a thin grid |
| b. Full, lr {5e-6, 1e-5, 2e-5}: 3 configs | Covers a gentler lr for an already contrastive model | +30 min, +$0.5 |
| c. J's 8-config grid (full + LoRA, alpha {0, 0.5}) | Literal reuse | ~390 min, worst case above $5; 4 of 8 configs are the teacher arms of D1 b |

## 4. GPU budget and stop rules (D3)

Jobs (g5 first, g6 fallback; g6e only if the cap admits it; `--region
us-west-2` when us-east-1 has no capacity). Worst cases are computed by
`budget.worst_usd` with `config.toml` (95 GB gp3, 5 attempts x 5 min boot) at
the planning prices g5 $0.92, g6 $0.70, g6e $2.00 per hour (probe 3).

| job | content | estimate | `max_minutes` / ETA limit (g5) | worst case g5 / g6 / g6e |
|---|---|---|---|---|
| `gm737-cre-grid` | 2 configs x 2 epochs (~28-30 min each, J's 1697 s per config), epoch-0 dev, dev evals | ~70 min, ~$1.2 | 140 / 125 | $2.56 / $2.95 / $3.65 |
| `gm737-cre-final` | frozen config + shuffled control; each exported fp32, R1 int8 at alpha 0.7, C-P, C-P2 (J's final: 81 min) | ~90 min, ~$1.4 | 180 / 150 | $3.18 / $3.71 / $4.46 |
| `gm737-cre-qat` (conditional, section 5) | QAT self-distillation from the final weights, export (GM-736 section 1.3 estimate: ~45 min) | ~45 min, ~$0.7 | 90 / 82 | $1.78 / $2.00 / $2.65 |
| **GM-737** | | **~$2.6 without QAT, ~$3.3 with** | | **$7.52 (g5)**; cap **$8.00**, hard stop **$9.50** |

The 2x margin over the estimate follows GM-730 S2; the first step's probe
replaces the estimate (`--eta-limit-minutes`, exit 76).

| option | benefit | risk |
|---|---|---|
| **a. A separate GM-737 ledger (`gm737-*` runs), cap $8.00, hard stop $9.50 (Recommended)** | Same shape as GM-738; GM-730's closed $20 rule does not interfere | A third ledger in `budget.py`; the month total is printed next to each check |
| b. Cap $5.00 without the QAT reserve; QAT needs a new owner raise | Smaller exposure | Contradicts "Слить QAT с GM-737": the QAT stage would wait for another round trip |

### Stop rules (pre-registered)

- **S0 recipe controls (laptop, before any GPU job; no spend on failure):**
  C-R1: the training-side load of the pinned CRE (lock of section 8, with
  einops) gives CLS vectors within cosine distance 1e-4 of the GM-703 fp32
  ONNX (`gm703/models/coderankembed-fp32`) on 1,000 structured texts and the
  20 prefixed queries of the parity sample. C-R2: our cre export of the
  unmodified model, quantised by R1 at alpha 0.7 s7, reproduces GM-736's gate
  (median 0.9957 +- 0.001 on the frozen sample). C-0: laptop CPU dev MRR of
  the unmodified CRE (CLS, prefix) is recorded (M4). Any failure: stop and
  diagnose.
- **S1 base replica:** the grid's epoch-0 dev MRR differs from C-0's by more
  than 0.003 -> the training path differs from the eval path (pooling,
  prefix, truncation); stop after the grid, no final.
- **S2 probe:** a job's ETA above its limit -> exit 76 (existing).
- **S3 money:** `budget.py` refuses a job whose worst case would pass the
  GM-737 cap; at $9.50 cumulative everything stops and `verify-clean` runs.
  **Month rule:** refused when the current UTC month's pulled total plus the
  job's worst case passes $45 (the $50 kill switch lags by hours; $5 margin).
- **S4 dev gate (before the final job):** the selected (config, epoch) must
  reach **dev MRR >= 0.5448** (J's dev MRR, same dev set, same batches). Below
  it, CRE-ft cannot be expected to pass "dMRR lower > 0 vs J" on v2; no final
  job, report "CRE-ft does not beat J on dev".
- **S5 shuffled control:** C-S (positives deranged, same frozen config) must
  not beat its base on dev (eval_checks `s5`) nor on v2 against
  `coderankembed-int8sq-structured` (paired lower bounds of dMRR and dr@10 <=
  0). Beats base -> invalid, no verdict.
- **S6 launcher incident** as GM-730: halt everything until the owner reviews.
- **S7 quantisation chain:** section 5; its terminal "no int8 recipe" is a
  no-go for GM-737 (the acceptance asks for an int8).
- **S8 eval validity:** `report` validity (controls, floor parity vs jina)
  fails -> inconclusive, no verdict.

Stage structure (GM-738's A/B): **stage A** = grid -> S4 -> final (GPU);
**stage Q** = the quantisation chain (laptop, conditional GPU); **stage B** =
v2 eval and the cost pass (laptop). Each stage starts only after the previous
one passes.

## 5. Quantisation and the QAT decision point (D4)

Owner, verbatim: "Слить QAT с GM-737". QAT runs only if the R1 recipe no
longer holds the Q-D gate on the fine-tuned weights. Fine-tuning can change
the activation outliers smoothing relies on (GM-736 section 0.1: LayerNorm
outputs with max/median ratios of 10-28), so R1 is re-checked, not assumed.

Check order (each step runs only if the previous one missed):

| # | where | what | pass -> |
|---|---|---|---|
| Q0 | instance, end of the final step | export fp32 (rotary pre-built), C-P, then R1 at the GM-736 alpha 0.7, s7, calibrated on `gm736/calib_sample.jsonl`; C-P2 on the dev set (int8 dev MRR >= fp32 dev MRR - (base CRE's own R1 gap + 0.01)) | an early signal only; the binding check is Q1. Also saves the best weights (`weights/model.safetensors` + sha256) for a QAT start |
| Q1 | laptop | `gm736/recipe.py --sweep 0.3,0.4,0.5,0.6,0.7 --weights s7 --fp32-dir <pulled onnx-fp32>` on `select_sample.jsonl`, `--export` at the best alpha, `--gate` on the frozen parity sample (median >= 0.99, p1 >= 0.9290, size <= 161,895,621 B, Q-F), plus a laptop C-P2 of the exported int8 | stage B |
| Q1b | laptop | only if Q1's best alpha is 0.7 (the edge): sweep {0.8, 0.9}; the gate runs again only on a new best alpha | stage B |
| Q2 | laptop | R2 of GM-736 (`--sensitivity`, `--greedy` within the size budget) on top of the best alpha, then the gate | stage B |
| Q3 | GPU, `gm737-cre-qat` | QAT (below) from the saved final weights, export fp32; on the laptop the plain s7 recipe and the R1 sweep are both tried on the QAT'd fp32, the higher selection median is gated once | stage B |
| Q4 | | QAT export misses the gate or C-P2 | **stop: "no int8 recipe for CRE-ft"**, report each step's Q-D, the fp32 numbers as informational; GM-737 is a no-go |

The shuffled control is quantised with the same recipe and alpha as the
final model (no selection of its own).

**QAT stage (designed in GM-736 section 1.3, carried over):** fake quantisation
emulating s7 exactly with STE (per-channel 7-bit weights on the 60 MatMuls:
12 x Wqkv, out_proj, fc11, fc12, fc2; per-tensor dynamic uint8 activations on
their inputs; the word and token-type Gather tables per tensor); loss
self-distillation to the frozen fine-tuned fp32 CLS vectors (1 - cos + 0.1 x
MSE), teacher vectors computed once at the start; GM-456 train texts and
queries (prefixed), max len 256, lr 1e-5, fp32 (no autocast inside fake
quant), steps sized by the probe, seed 737. It starts from the final job's
saved safetensors, not from the ONNX (`trainlib.onnx_params` maps BERT
initializer names; NomicBert's traced names are not checked).

| option | benefit | risk |
|---|---|---|
| **a. Conditional QAT job after Q1-Q2 miss, launched by rule within the cap (Recommended)** | No GPU spend if R1 still holds (the likely case: R1 had a 0.0057 median margin on base CRE); CPU steps Q1b/Q2 are tried first for free; this approval covers the launch | A second boot (~5 min, ~$0.1) and one pull/upload hop when QAT is needed; the QAT code is written and tested even if it never runs |
| b. QAT always, inside the final job, both exports pulled | One GPU job; both quantisations compared on data | Spends ~$0.7 that R1 probably makes unnecessary; mixes fine-tune and QAT effects in one step; G1 forces it into the same step |
| c. Conditional QAT, but an owner go before the launch | Owner sees the Q-D numbers first | One more round trip; the owner already merged QAT into this task |

## 6. Go/no-go gates (D5)

Stage B arms (appended `variants.toml` rows, cloned from
`coderankembed-int8sq-structured`: CLS, 768, 1024, the prefix, structured):

| arm | role |
|---|---|
| `gm737-cre-full-int8sq-structured` | candidate (quality) |
| `gm737-cre-shuf-int8sq-structured` | C-S (informational row, never `role = control`) |
| `gm737-cre-full-fp32-structured` | informational: int8 cost of the recipe |
| `gm737-cre-full-int8sq-structured-words-shuffled` | informational (word-order gap, as J) |
| existing: `jina-v2-base-code-int8-structured`, `gm730-jina-full-int8-structured` (J), `coderankembed-int8sq-structured` (CRE base int8), `random`, `shuffled` | references and controls |

Reports (all from the same runs; the GM-703/736 pipeline `gm703/measure.sh
--from 3` per arm):

1. **G-A, D9 vs jina int8:** `report --reference
   jina-v2-base-code-int8-structured`. Pass = the quality-candidate gates: Q1-Q5
   (Q5: false-alarm delta point <= 0, upper <= +5 pts, pooled), lower bounds of
   dr@10 > 0 and dMRR > 0.
2. **G-B, vs J:** `report --reference gm730-jina-full-int8-structured`. Its
   validity line fails on floor parity for a fine-tuned reference (GM-730 M1,
   GM-736 section 6), so the paired bounds are read from the JSON (`arms.<arm>.gates`,
   `splitDeltas`), not from the verdict.
3. **C-S:** `report --reference coderankembed-int8sq-structured` for the
   shuffled arm (S5).
4. **Costs:** `measure_costs.sh` on g-mesh, 3 interleaved rounds, candidate vs
   jina int8 (J has jina's graph and size, so its costs are jina int8's).
5. GM-434 table set per language, confirm and GM-398 subsets (as GM-736 step 9).

**Pre-registered go rule:**

- **GO** = G-A pass **and** G-B pass **and** costs pass (pass time <= 1.5x
  jina int8, max RSS <= 1.2x, size <= 162 MB, query ms reported) on a cost pass
  where the load gate never warned.
- **GO pending costs** = G-A and G-B pass, but the cost pass ran under load
  (any WARN of the load gate). No adoption claim until a quiet re-run.
- **NO-GO** = anything else; the report names the first failing gate. "Beats
  jina int8 but not J" is a no-go for GM-737 (J stays the candidate).

| option for G-B | benefit | risk |
|---|---|---|
| **a. Vs J: dMRR lower > 0, dr@10 lower >= -1.0 pt, Q5 (false alarm vs J) upper <= +5 pts (Recommended)** | Same shape as GM-730 D8a, which the owner chose for J vs the adapter; Q5 vs J guards the known CRE weakness against the model it would replace | A CRE-ft with a small r@10 loss and an MRR gain passes |
| b. Both lower bounds > 0 vs J | Strictly better on both | Needs a large gain; may reject a real MRR win |
| c. Point estimates better than J, plus G-A | Easy to meet | Noise can decide; not CI-based |

**Pre-registered expectations** (checked in the results doc):

1. Dev: CRE epoch 0 above jina's 0.4310 (CRE base v2 MRR is 0.073 above jina
   int8); CRE-ft best epoch 1, as all 8 J configs.
2. v2: CRE-ft int8 MRR within +-0.03 of J; which side is open.
3. Q5: the main risk. Fine-tuning moved jina's false alarms down in go and
   rust (J 2.4 / 5.8 vs 4.1 / 8.7) while python rose (7.4 vs 0.0); CRE starts
   much higher (15.5 / 12.0 / 25.0 / 11.2 at fp32). A Q5 pass vs jina int8 is
   possible, not expected.
4. int8 vs fp32 of CRE-ft within -1.0 pt r@10 and -0.010 MRR (as GM-736).
5. Size ~139 MB (0.85x jina int8); pass time and query ms uncertain (GM-736's
   cost pass ran at load 10-450).

## 7. Edit map for the code slice

Line ranges are of the worktree at `1bb4976f` (release-4.36.0 tip).

Trainer `eval/training/gm730/train_encoder.py` (every change behind `--model cre`):

| lines | function | change |
|---|---|---|
| 1-77 | docstring | route cre: CLS, prefix, NomicBert, Q0 export |
| 86 | `MODELS` | `"cre": ("cre", "cre", "cre")` |
| 91-100 | `load_model` | cre through `export.load_torch("cre")` (custom-code check first); LoRA unchanged (unused) |
| 103-106 | `encoder_layers` | `encoder.layers` when the base has no `encoder.layer` |
| 133-143 | `embed_fn` | `pooling` argument: CLS for cre, mean otherwise (callers :291, :380) |
| 146-180 | `Data.__init__` | for cre, prefix every train and dev query text (`QUERY_PREFIX` imported from `gm703/export_coderankembed.py:36`), once |
| 406-423 | `ort_dev_eval` | CLS pooling for cre |
| 426-470 | `export_final` | cre branch: export via `gm703 export_onnx` (rotary prebuild) + tokenizer + an `EXPORT.json` that `gm736/recipe.py cmd_export` can merge; C-P with CLS; Q0 int8 by `gm736/smooth.smoothed_int8(alpha 0.7, "s7")` with absmax from `calib_sample.jsonl`; the base gap through the same path; save `weights/model.safetensors` + sha256 |
| 473-617 | `run` | route cre; `--stage qat` dispatch to the QAT loop (or a new entry, below) |
| 636-683 | `parse` | `--model cre`; `--stage qat`, `--init-weights F --init-sha256 H --steps N` |

Export and snapshots:

| file:lines | change |
|---|---|
| `export.py:50-56` `PARITY_TOKENS`, `MODELS` | `"cre": ("cre", "embed", ["input_ids", "attention_mask"], "last_hidden_state")`, parity tokens 1024 |
| `export.py:78-86` `load_torch` | cre: `trust_remote_code=True`, `add_pooling_layer=False` |
| `export.py:145-155` `export_dir` | cre delegates to `gm703 export_onnx` (prebuild) instead of the generic `export_onnx` |
| `export.py:325-362` `torch_forward`, `max_cos_dist`, `parity_embed` | a pooling argument (CLS for cre); default mean, so gte/jina results are unchanged |
| `snapshots.py:41-67` `PINS` | `"cre": ("nomic-ai/CodeRankEmbed", "3c4b60807d71f79b43f3c4363786d9493691f8b1", {config.json: 5ff856a4…, tokenizer.json: 91f1def9…, tokenizer_config.json, special_tokens_map.json, vocab.txt, modeling_hf_nomic_bert.py: 502ccfb9…, configuration_hf_nomic_bert.py: 8632792e…, model.safetensors: 827529bc…}, {})` (sha256s of section 11, probe 3; full values in the code slice, recomputed from the files) |
| `requirements.in`, `requirements-linux-cu121.txt`, `requirements.txt` | add `einops` (gm703 pins 0.8.2), hash-locked |

QAT (new, only exercised if Q3 triggers):

| file | change |
|---|---|
| new `eval/training/gm730/qat_cre.py` | `targets(model)` (the 60 NomicBert Linears + 2 tables), `fq_weight_s7` (per output channel, 7-bit symmetric, as `reduce_range=True` QInt8), `fq_act` (per-tensor dynamic uint8, padding semantics per M8), `wrap`/`unwrap` keeping parameter names (as `qat.py:188-260`) |
| `train_encoder.py` (`--stage qat`) | load `--init-weights`, check sha256, teacher CLS vectors once, self-distillation loop with `trainlib.Checkpointer` and `Probe`, export as Q0 without int8 (int8 is laptop Q3) |

Jobs, gates, budget:

| file:lines | change |
|---|---|
| `make_jobs.py:59-69` `MAX_MINUTES`, `ETA_LIMIT_MINUTES` | `cre-grid` 140/125, `cre-final` 180/150, `cre-qat` 90/82 |
| `make_jobs.py:80-97` `ROUTES`/`ALL_ROUTES`, `ENTRY`, `COMMON`, `CONTROL`, `SNAPSHOT` | route `cre`: `COMMON["cre"]` = J's with `--model cre`; control shuffled; snapshot cre |
| `make_jobs.py:111-139` `grid` | `cre`: `[("full-lr1e-5-a0", J_FROZEN), ("full-lr2e-5-a0", lr 2e-5)]` per D2 |
| `make_jobs.py:150-171` `data_sets` | cre: GM-456 queries set + `hf_set("cre")`; no teacher set (D1 a) |
| `make_jobs.py:178-188` `TASK`, `prefix` | `gm737` for `cre-*` |
| `make_jobs.py:275-308` `qat_job` | a cre variant: start from a pulled `gm737-cre-final` run's `weights/model.safetensors` (sha256 against `train.json`), shipped as a `[[data]]` set |
| `make_jobs.py:339-372` `main` | `--route cre`, `qat --route cre` |
| `budget.py:30-60, 119-155` | `GM737_ROUTES = ("cre",)`, `GM737_CAP = 8.00`, `GM737_HARD_STOP = 9.50`, `LEDGER_ROUTES["gm737"]`; the month rule (`month_total + worst <= 45`) for every ledger |
| `freeze.py:72-81` `s4` | cre: `best mrr >= 0.5448` (J's dev MRR); `select` unchanged |
| `freeze.py:84-99` `select` | cre also records S1: epoch-0 MRR vs the C-0 value passed by `--base-mrr` (+- 0.003) |
| `register_arms.py:45` `BASE_ROW` | `"cre": "coderankembed-int8sq-structured"` |
| `register_arms.py:150-164` `register_embed` | accept the `gm737-` prefix |
| new `eval/training/gm737/run_measure.sh` | `--dry`, `pre` (S0), `freeze`, `quant` (Q1-Q2, then writes the QAT TOML only if both miss), `eval` (stage B: arms, `gm703/measure.sh --from 3` per arm, the three reports, eval_checks C-S, the go rule) as GM-738's script: bash, fail-fast, one summary file |
| new `eval/training/gm737/go_rule.py` | reads the G-A and G-B report JSONs and the cost summary; prints each clause; exit 0 go, 4 go pending costs, 1 no-go |

Not touched: `core/`, the variant rows already present, `gm736/recipe.py` and
`smooth.py` (called with `--fp32-dir`, `--models`, `--work`), the jina and gte
training paths.

**Callers and references relied on.** All from grep in this worktree (the
g-mesh index answered for the main checkout, see section 12):
`embed_fn` <- `train_step` :291, `dev_eval` :380; `export_final` <- `run` :612
and `test_gm730_train.py:302`; `encoder_layers` <- `grad_checkpoint` :121 and
`test_gm730_train.py:582`; `export.load_torch` <- `train_encoder.load_model`
:94, `export_final` :452, `export.recipe_control` :433, `train_ce.py:180`,
`test_gm730_export.py:110`; `export.mean_pool` <- `max_cos_dist` :345,
`ort_dev_eval` :418, `test_gm730_export.py:93-94`; `export.torch_forward` <-
`parity_embed` :360, `parity_ce` :366, `train_ce.py:199`,
`test_gm730_export.py:260`, `test_gm734_qat.py:450`; `export.MODELS` <-
`export.py:82, 147, 327, 424`, `test_gm730_export.py:239`.

## 8. Behaviours the tests slice must pin

1. `--model jina` and `gte-small`: `train_step` loss and gradients, dev ranks
   and `result.json` bytes equal today's on the CPU fixture.
2. cre pooling is CLS in training, dev, ORT dev and C-P (hand fixture: a
   hidden state whose CLS and mean differ).
3. The prefix is applied to cre queries exactly once (train, dev), never to
   docs, never to jina/gte queries.
4. `encoder_layers` on a tiny random NomicBert (`gm703 load_model(n_layer=2)`)
   returns its 2 blocks; `--grad-checkpoint` gives bit-equal loss and
   gradients on CPU, and leaves no per-instance `forward` after turning off.
5. cre export: rotary pre-built; C-P passes at lengths 1, 7 and > the dummy
   length; a planted 1.01 row fails it.
6. Q0: the int8 is R1 at alpha 0.7 s7 with the calibration sample's sha256
   recorded; C-P2 uses the base's R1 gap; the saved safetensors hash equals
   `bestParamsSha256`.
7. `budget.py`: the gm737 ledger excludes gm730/gm738 runs; refusal at the
   $8.00 cap, at $9.50, and by the month rule.
8. `freeze.py` cre: S4 fails below 0.5448 and `make_jobs final` refuses; S1
   fails beyond 0.003.
9. `make_jobs.py`: the generated `gm737-cre-{grid,final}` TOMLs equal the
   committed ones for g5/g6/g6e; seed 730; no teacher set.
10. `snapshots.verify("cre")` refuses a tampered modeling file.
11. `register_arms`: a gm737 row clones the CRE int8 row's spec (cls,
    prefix, 1024) and refuses a tokenizer that differs from it.
12. `qat_cre`: wrapped with fake quant off equals the plain model bit for
    bit; `fq_weight_s7` equals ORT's s7 weights on a tiny graph; the
    self-distillation loss is 0 at the start without fake quant.
13. `run_measure.sh quant`: Q1 pass -> no Q1b/Q2/QAT; Q1 at the edge -> Q1b;
    Q2 runs only after Q1/Q1b miss; the QAT TOML is written only after Q2
    misses.
14. `go_rule.py`: each clause flips its verdict on a planted report JSON.

Controls (revert the code, the test must fail): 1 (prefix for every model),
2 (mean pooling for cre), 4 (`encoder_layers` back to `encoder.layer`), 6
(plain s7 instead of R1), 7 (drop the month rule), 8 (S4 inverted), 13 (skip
Q2), 14 (drop the Q5-vs-J clause): 8 controls, one per behaviour group that
can silently change a verdict or a spend.

## 9. Must confirm

| id | what | when |
|---|---|---|
| M1 | Cost Explorer: December month-to-date (GM-738's $2.39 plus anything since) vs the pulled ledger; room under $50 | before the first job |
| M2 | transformers 4.48.3 + torch 2.2.2 (the gm730 lock; GM-703 used 4.46.3) load the pinned CRE code offline with einops added, and S0's C-R1 holds | code slice, laptop |
| M3 | Linux cu121 and macOS locks resolve with einops; the instance venv builds | code slice |
| M4 | C-0: laptop CPU dev MRR of the unmodified CRE (CLS, prefix, 3,198 dev queries x 3,851 nodes) | before the grid (S1 reference) |
| M5 | GPU memory: NomicBert attention is plain matmul + softmax (no SDPA); a CPU dry run measures saved activations per token with checkpointing, as GM-730 did for jina, for batch 32 x 8 at 256 | code slice, CPU |
| M6 | bf16 autocast over NomicBert's rotary cache and SwiGLU gives finite losses on the CPU dry run and on the GPU probe | dry run, probe |
| M7 | Q5 mechanism on existing v2 runs (seconds, informational): CRE fp32 false alarms by FIT-pool part (NL fit vs the mechanical name queries) and per corpus; tells whether NL fine-tuning can reach the failure | before stage B; not a gate |
| M8 | The padding semantics of the Q-D measurement (`parity.py` batch 8, padded) for `fq_act` in QAT | only if Q3 triggers |
| M9 | `gm736/recipe.py` accepts a GM-737 `--fp32-dir` (needs `EXPORT.json`, `tokenizer.json`), with `--models`/`--work` under `$GMESH_DATA/gm737` | code slice dry run |
| M10 | J's v2 runs and the CRE base int8 runs are present; `report --reference gm730-jina-full-int8-structured` runs on them | before stage B |
| M11 | Spot capacity per region; `verify-clean` before and after every job | every job |
| M12 | A quiet window for the cost pass (load < 7 throughout; GM-736's pass saw 10-450) | stage B |
| M13 | The probe's s/step vs section 4, per job | every job |

## 10. Risks

- Q5 may stay failed: no part of the recipe targets the score level of a
  correct hit. A Q5 failure costs ~$3 to discover; there is no dev proxy.
- CRE's pre-training data (not inspectable) may include GM-456 repos or eval
  v2 corpora; this holds for jina as well and is not checkable here.
- R1's alpha was at the grid edge on base CRE; the fine-tuned weights may want
  alpha > 0.7 (Q1b covers 0.8 and 0.9).
- Two lr points: a CRE-specific optimum outside them is missed; S4 tells
  whether the grid reached J at all.
- The cost pass on a shared laptop: "GO pending costs" is the likely best
  outcome without a quiet window.

## 11. Probes (this slice)

All read-only, `uptime` load 2.4-3.2 at the time.

1. J grid per-config dev results: `result.json` and `train.json` of
   `gpu-runs/gm730-jina-grid-7e52ebacef05-20261120T1711/out/*/`, and the J
   final's `export.json` and `cost.json`.
2. CRE tokenizer lengths: `tokenizers` over GM-456 `v0.4-full/queries.jsonl`
   with the prefix and over `gm730/windows/{train,dev}/texts.jsonl`
   structured texts (`real 1.58 user 3.94`; `real 1.01 user 4.37`).
3. sha256 of the pinned CRE snapshot files (`shasum -a 256` on the resolved
   blobs): model.safetensors `827529bcd58aef0d9082e66eeff7e7d53a02f62bd005f841a26b3d3e2fb17ebe`
   (546,938,168 B), tokenizer.json `91f1def9b9391fdabe028cd3f3fcc4efd34e5d1f08c3bf2de513ebb5911a1854`,
   modeling `502ccfb9c2d5dac976109ac2f04dc3125d8540329e5d4af92bc587d6dc65edcd`,
   configuration `8632792e922e62ab1a6feaab15baf406e223c0547a21de23ab4f520b2b36d674`,
   config.json `5ff856a41d0f53ef2d74520627d464bd75c2efd8f26f381bd528654895c29b6c`.
   Worst cases of section 4 from `budget.worst_usd` with `eval/gpu/config.toml`.

## 12. Code facts relied on (and how they were found)

- g-mesh: `get_file_outline eval/training/gm730/train_encoder.py` answered
  from the **main checkout's** index (463 lines; the worktree file has 692,
  with GM-738's absent term). No `select_project` tool was exposed in this
  session, so the worktree could not be selected; every outline, caller and
  line range here comes from `grep -n` in the worktree instead.
- `train_encoder.py`, `trainlib.py`, `make_jobs.py`, `budget.py`,
  `freeze.py`, `register_arms.py`, `export.py`, `qat.py`, `snapshots.py`:
  outlines by `grep -nE "^(def |class )"`, functions read by `sed -n` on their
  lines.
- `gm703/export_coderankembed.py` (`QUERY_PREFIX` :36, `load_model` :82,
  `prebuild_rotary` :99, `export_onnx` :130), `gm736/recipe.py` (constants
  :41-46, `Ctx`, `cmd_sweep`, `cmd_export`, `cmd_gate`, CLI), the CRE rows of
  `eval/embedding/v2/variants.toml`: grep and line reads.
- The code archive on the instance is `git archive` of a clean HEAD
  (`gpu_train.py:752-761`), so `eval/embedding/gm703`, `gm736` and the
  calibration sample are present there.

## 13. Decisions for the owner

- **D1 teacher:** a. gold-only, alpha 0 (Recommended) / b. gte-mb windows,
  alpha {0, 0.5} / c. J as teacher.
- **D2 grid:** a. full, lr {1e-5, 2e-5} (Recommended) / b. full, lr {5e-6,
  1e-5, 2e-5} / c. J's 8-config grid.
- **D3 budget:** a. GM-737 ledger, cap $8.00, hard stop $9.50, month rule $45
  (Recommended) / b. cap $5.00, QAT by a later raise.
- **D4 QAT:** a. conditional job after Q1-Q2 miss, by rule (Recommended) /
  b. QAT always in the final job / c. conditional, owner go before launch.
- **D5 go rule vs J:** a. dMRR lower > 0, dr@10 lower >= -1.0 pt, Q5 vs J
  upper <= +5 (Recommended) / b. both lower bounds > 0 / c. point estimates.
