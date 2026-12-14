# GM-763: screen a large teacher embedder before a distilled student (design)

Design slice GM-763/S1, 2026-12-14, branch `feat/GM-763-teacher-screen` off
`release-4.37.0`. No model run. One read-only probe over stored v2 rankings
(section 3, FIT rows only) and the Hugging Face API reads of section 1.

Owner decision that framed the task, verbatim: "LoRA в диагностику, учитель —
задачей (Recommended)".

## 0. Summary

- **Question (step 1).** Does an off-the-shelf large code embedder, zero-shot,
  beat the fine-tuned CodeRankEmbed (CRE-ft, `gm737-cre-full-fp32-structured`)
  on eval v2 FIT by a margin large enough to survive fine-tuning, distillation
  into a 30-100 MB int8 student and quantisation (the GM-741 path)? If not,
  step 2 is not started.
- **Candidates:** `Qwen/Qwen3-Embedding-0.6B` (Apache-2.0, 0.6B) and
  `nomic-ai/nomic-embed-code` (Apache-2.0, 7.1B). Qwen3-Embedding-4B is an
  optional third arm (owner question Q2).
- **Go margin (pre-registered, section 4):** on FIT NL, the one-sided 95% lower
  bound of the paired pooled r@10 delta (teacher minus CRE-ft fp32) >= +3.0
  pts, MRR delta lower bound > 0, no language's r@10 delta below -3.0 pts
  (point), and name r@10 delta lower bound >= -2.0 pts. With the measured
  interval width (about +-2.5 to 2.9 pts for a different model) the teacher
  needs a point gain of about +5.5 to +6 pts r@10, i.e. FIT NL r@10 of about
  0.84 against CRE-ft's 0.782.
- **Where it runs (section 2):** the 7B model cannot run on this laptop
  (28.3 GB fp32 weights, 32 GB RAM, no usable GPU). Recommended: one GPU job
  encodes both teachers (estimate $1-1.5). The laptop-only alternative covers
  Qwen3-0.6B only, est. 3-6 h at low load (9-18 h at the load seen in GM-759).
- **Step 2 cost (section 7):** about $10 with Qwen3-0.6B as the teacher, from
  GM-730/GM-737 recorded spend; a 7B teacher cannot be fine-tuned within the
  $50 monthly kill switch on g5.

## 1. Candidates (card-verified 2026-12-14)

Sources: `https://huggingface.co/api/models/<id>?blobs=true` (licence from
`cardData.license`, parameters from `safetensors.total`, bytes summed over the
root `*.safetensors` siblings), `https://huggingface.co/<id>/resolve/main/config.json`,
`.../1_Pooling/config.json`, `.../config_sentence_transformers.json` and
`README.md`. Raw responses: `<scratchpad>/gm763/hf/`.

| | Qwen3-Embedding-0.6B | nomic-embed-code | Qwen3-Embedding-4B (arm T-q4, owner Q2) |
|---|---|---|---|
| URL | https://huggingface.co/Qwen/Qwen3-Embedding-0.6B | https://huggingface.co/nomic-ai/nomic-embed-code | https://huggingface.co/Qwen/Qwen3-Embedding-4B |
| revision (API `sha`) | `97b0c614be4d77ee51c0cef4e5f07c00f9eb65b3` | `11114029805cee545ef111d5144b623787462a52` | `5cf2132abc99cad020ac570b19d031efec650f2b` |
| licence (exact string) | `apache-2.0` | `apache-2.0` | `apache-2.0` |
| parameters | 595,776,512 (BF16) | 7,070,619,136 (F32) | 4,021,774,336 (BF16) |
| weights on disk | 1,191,586,416 B (bf16 safetensors); repo 1,207,489,041 B | 28,282,512,976 B (fp32 safetensors); repo 28,298,426,837 B | 8,043,592,088 B (2 bf16 safetensors shards) |
| architecture | `Qwen3ForCausalLM`, 28 layers, hidden 1024 | `Qwen2Model`, 28 layers, hidden 3584; base `Qwen/Qwen2.5-Coder-7B-Instruct` | `Qwen3ForCausalLM`, 36 layers, hidden 2560 |
| embedding dim | 1024 (MRL, 32-1024 per card) | 3584 | 2560 (MRL, 32-2560 per card; `1_Pooling` `word_embedding_dimension` 2560) |
| max sequence | card "32K"; config `max_position_embeddings` 32768 | config `max_position_embeddings` 32768 (card states none) | card "32k"; config `max_position_embeddings` 40960 |
| pooling | last token (`pooling_mode_lasttoken: true`), card loads the tokenizer with `padding_side='left'` | last token (`pooling_mode_lasttoken: true`) | last token (`pooling_mode_lasttoken: true`), same card code as 0.6B |
| query prompt | card default `"Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:"`; card recommends task-tailored instructions; documents get none | `"Represent this query for searching relevant code: "` (same as CRE); documents get none | card default as 0.6B; arm T-q4 uses T-q06's code-task prompt |
| software | card: `transformers>=4.51.0` | config written with transformers 4.45.2 | card: `transformers>=4.51.0`; config written with 4.51.2 |
| card reference output | `[[0.7646, 0.1414], [0.1355, 0.6000]]` for its 2x2 example (control C0) | none printed | `[[0.7534, 0.1147], [0.0320, 0.6258]]` (transformers example; C0) |

Considered and not taken:

| model | licence (API) | reason |
|---|---|---|
| `jinaai/jina-code-embeddings-0.5b` / `-1.5b` | `cc-by-nc-4.0` | non-commercial; outputs feed a shipped student |
| `Salesforce/SFR-Embedding-Code-400M_R` | `cc-by-nc-4.0` | same |
| `codesage/codesage-large-v2` | `apache-2.0` | nomic's card lists it below CodeRankEmbed-137M on CodeSearchNet in every language (e.g. Python 74.2 vs 78.4) |

A prior worth stating: nomic's own card puts nomic-embed-code only a few
points above CodeRankEmbed-137M on CodeSearchNet (Python 81.7 vs 78.4, Go 93.8
vs 92.7), and CRE-ft already gained +10 pts FIT NL r@10 over CRE base (section
3). A zero-shot teacher clearing +6 pts over CRE-ft is not the expected
outcome; the screen exists to find out cheaply.

## 2. Feasibility on this Mac

Machine (read in this slice): `hw.memsize` 34,359,738,368 B (32 GiB), Intel
Core i7-1068NG7, 4 physical / 8 logical cores, x86_64, Intel Iris Plus
(1.5 GB shared). `torch.backends.mps.is_available()` is `False` in the
`gm730/venv-probe` venv (torch 2.2.2, transformers 4.48.3). Device: CPU only.
`uptime` at the probe: load 24-225 (other sessions).

Work to encode: 15,625 candidate nodes (excalidraw 2,758, g-mesh 6,774, gin
1,547, py-requests 961, ripgrep 3,428, task-tracker-mcp 157; the manifests'
`nodeCount`) and 2,586 FIT queries (639 NL positive, 168 NL absent, 879 name
positive, 900 name absent). The 845 held-out (TEST) queries are never encoded.

Throughput basis: **recorded**, not measured here. `coderankembed-fp32-structured`
(137M, ONNX on CPU, batch 1, structured text, 1024 tokens) embedded the 15,625
nodes in 2,528.9 s total (sum of `embedNodesMs` in its six `timings.json`),
load not recorded. Scaled by parameter count:

| teacher | ratio to CRE | laptop node encoding (quiet) | at GM-759's load | verdict |
|---|---|---|---|---|
| Qwen3-0.6B fp32 | 4.35x | ~3.1 h by FLOPs, 3-6 h allowing torch-vs-ORT overhead | 9-18 h | feasible, slow |
| nomic-embed-code | 51.6x | ~36 h, and 28.3 GB fp32 weights in 32 GiB RAM; the CPU has no bf16 matmul | - | **not feasible** |

The laptop path also needs a new venv: both existing venvs pin transformers
4.48.3, below the 4.51.0 the Qwen3 card requires, and torch 2.2.2 is the last
x86_64 macOS wheel (M1 below).

GPU path (recommended, Q1): one job on the GM-457 launcher, both teachers in
sequence, bf16 on an A10G (24 GB; 7B bf16 is about 14.1 GB of weights).
Cost basis: g5.2xlarge spot billed $0.899 for 0.977 h (GM-737 grid) and
$1.242 for 1.349 h (GM-737 final); the RR teacher job, the closest shape
(score a fixed set with a frozen model), billed $0.324 for 0.376 h (GM-730).
No 7B throughput is recorded, so the job carries an ETA gate (as
`score_teacher.py --eta-limit-minutes`) and `max_minutes = 90`: worst case
about 1.5 h, $1.4. Inputs shipped: the node texts of the six eval corpora and
the FIT query texts only (Q3 on shipping private corpora).

## 3. Baselines on FIT (probe, stored runs, no model run)

`<scratchpad>/gm763/probe/fit_probe.py` reads each arm's stored
`rankings.jsonl`, drops every held-out row before any metric, and uses
`rerank_eval.hit10`, `rr` and `bootstrap` (pooled = mean of language means;
interval = 5th/95th percentile of 10,000 resamples, seed 763, so the lower
bound is one-sided 95%). `time -p` real 40.2 s, user 17.2, sys 8.4, load 225
at start. Output: `<scratchpad>/gm763/probe/fit_probe.out`.

FIT NL positives n = 639 (go 146, python 175, rust 169, typescript 149):

| arm | r@10 [lo, hi] | MRR [lo, hi] | go / python / rust / ts r@10 |
|---|---|---|---|
| CRE-ft fp32 (gate reference) | 0.782 [0.756, 0.807] | 0.549 [0.523, 0.575] | 0.863 / 0.851 / 0.609 / 0.805 |
| CRE-ft int8 (shipped candidate) | 0.776 [0.749, 0.801] | 0.546 [0.520, 0.573] | 0.856 / 0.851 / 0.609 / 0.785 |
| CRE base fp32 | 0.682 [0.652, 0.712] | 0.442 [0.414, 0.469] | 0.705 / 0.749 / 0.544 / 0.732 |
| jina int8 (shipped) | 0.606 [0.575, 0.637] | 0.377 [0.351, 0.402] | 0.712 / 0.646 / 0.408 / 0.658 |
| J (gm730 jina-ft int8) | 0.732 [0.704, 0.759] | 0.479 [0.453, 0.506] | 0.829 / 0.811 / 0.515 / 0.772 |
| random | 0.012 | 0.006 | |

FIT name positives n = 879: CRE-ft fp32 r@10 0.966, MRR 0.827; CRE base
0.988 / 0.905; jina int8 0.930 / 0.768. Fine-tuning cost CRE 7.8 pts of name
MRR, so a base teacher may do well here.

Paired deltas vs CRE-ft fp32, FIT NL r@10 (points, [lo, hi], half-width):
CRE base -9.98 [-12.44, -7.56] 2.44; jina int8 -17.63 [-20.56, -14.68] 2.94;
J -5.06 [-7.57, -2.66] 2.46; CRE-ft int8 -0.67 [-1.46, +0.01] 0.74. Name
r@10 half-widths for different models: 0.96-1.52.

## 4. Go rule for step 2 (pre-registered, set before any teacher run)

Reference: CRE-ft fp32 (`gm737-cre-full-fp32-structured`), not int8, so the
teacher is compared at full precision with the strongest form of the model it
must beat. All on FIT, paired per query, `rerank_eval.bootstrap`, seed 763,
10,000 resamples. Gated arm: one per teacher, fixed here (section 5); the
best teacher arm that passes all four clauses is the step 2 teacher.

| clause | rule |
|---|---|
| G1 | FIT NL pooled r@10 delta, lower bound >= **+3.0 pts** |
| G2 | FIT NL pooled MRR delta, lower bound > 0 |
| G3 | every language's FIT NL r@10 delta, point >= **-3.0 pts** |
| G4 | FIT name pooled r@10 delta, lower bound >= **-2.0 pts** |
| validity | C0-C4 of section 6 pass |

Outcomes: all pass -> **go** (step 2 still needs owner budget). G1 point
>= +3.0 but lower bound below -> **borderline**, reported as no-go, owner
decides (Q4). Otherwise -> **no-go**, stop and report.

Why +3.0 on the lower bound:

1. The student is smaller than CRE-ft (30-100 MB int8 against 140.0 MB), so
   it must beat CRE-ft with less capacity. The repo has no case of an
   embedding student keeping a teacher's edge: GM-436's distillation onto
   gte-small added nothing over gold labels (r@10 0.533 vs 0.536), the
   GM-730 gte-small student stopped at S4 (dev MRR 0.4006 vs J 0.5448), and
   GM-737 section 2 records the gte-mb KL teacher losing 4 of 4 paired J
   configs.
2. int8 costs about 0.7 pt r@10 on this recipe (CRE-ft: -0.67 on FIT).
3. +3.0 is about the resolution the screen has: a different model's FIT
   delta carries a half-width of 2.4-2.9 pts, so G1 needs a point gain of
   about +5.5-6 pts. A smaller margin would send a ~$10 GPU step plus three or
   four slices after a gain the distillation is likely to lose.
4. The rule is deliberately one-sided against false goes; its cost is a
   possible false no-go for a teacher whose gain comes mostly from its own
   fine-tune (Q4 offers a path for that).

G3 at -3.0 point: per-language n is 146-175, so this is a guard against a
language collapse, not a noise test. G4: name lookup is half of the shipped
floor-fitting population; a teacher worse on names would teach the student
the wrong thing there.

## 5. Arms and metrics

| arm | model | query prefix | role |
|---|---|---|---|
| T-q06 | Qwen3-Embedding-0.6B, fp32 laptop / bf16 GPU | `"Instruct: Given a code search query, retrieve the code symbol (function, method or type) that the query describes\nQuery:"` (written for this task, as the card advises) | **gated** |
| T-q06-web | same | the card's default `query` prompt | informational |
| T-nec | nomic-embed-code, bf16 | `"Represent this query for searching relevant code: "` | **gated** (GPU route only) |
| T-q4 | Qwen3-Embedding-4B (if Q2) | as T-q06 | gated |
| T-x-ws | the best gated arm, node words shuffled (seed 763) | as its arm | control C4 (GPU route) |
| CRE-ft fp32, CRE-ft int8, CRE base fp32, jina int8, J, random | stored runs | | references, no encoding |

Common to all teacher arms: node text = the `structured` form
(`gm423_token_lengths.form_text("structured", doc, sig, full)`), the same as
CRE-ft; truncation 1024 tokens of the teacher's own tokenizer; last-token
pooling, left padding, L2 normalisation; cosine over all candidates of the
corpus; top 100 kept (`rerank_eval.KEPT_HITS`); full embedding dimension (no
MRL truncation).

Metrics per arm (FIT only): NL r@10 and MRR, pooled and per language; name
r@10 and MRR; paired deltas vs CRE-ft fp32 and vs jina int8; at each arm's
own FIT-fitted floors (`rerank_eval.fit_floors`, 3% budget), CW positives,
CW absent and misled per language (`rerank_eval.gm434` with the keep
predicate "not mechanical and not held out" for NL, "mechanical" for name).
Floor metrics are in-sample (the floors are fitted on the same FIT rows) and
informational only: the teacher is never shipped, its floors never matter.
No CE rerank stack: the screen ranks embedders, the stack belongs to the
student's own gates in step 2.

## 6. Controls

- **C0 card reproduction.** Qwen3 arms reproduce the card's 2x2 example within
  0.005 (`[[0.7646, 0.1414], [0.1355, 0.6000]]`, computed with the card's
  web prompt) before any corpus text is encoded; proves pooling, padding side
  and prompt joining.
- **C1 ranker parity.** The screen's rank-and-score code, fed the stored
  `vectors.bin`/`query_vectors.bin` of `gm737-cre-full-fp32-structured`,
  reproduces the stored `rankings.jsonl` top-10 ids for every FIT query (ties
  at equal score excepted) and the section 3 numbers to the last digit.
- **C2 candidate set.** Per corpus, the sha256 of the encoded node ids equals
  the CRE-ft manifest's `nodeIdsSha256`; otherwise STOP. The structured-text
  port's agreement with Rust is already pinned by
  `embedding::text::tests::matches_the_python_port_on_the_fixture`
  (`core/src/embedding/text.rs:498`).
- **C3 TEST untouched.** The query list written for encoding and every
  output manifest contain zero ids with `held_out` true; asserted before the
  encode step and again before scoring.
- **C4 broken arm.** On the GPU route, T-x-ws must fall below the gated arm by
  more than 10 pts FIT NL r@10 (CRE-ft's words-shuffled arm fell 8.8 pts on
  v2 pooled in GM-737); random stays at about 0.01. On the laptop route C4 is
  skipped (it doubles a multi-hour encode) and the report says so.

## 7. Step 2 GPU cost (only if go and owner budget)

From recorded spend, scaled by parameters where the model changes:

| item | basis | estimate |
|---|---|---|
| teacher fine-tune grid, 2 configs, Qwen3-0.6B full FT | GM-737 CRE grid 0.977 h / $0.899 on g5.2xlarge x 4.35 | ~4.3 h, ~$3.9 |
| teacher final | GM-737 final 1.349 h (0.6 h training x 4.35 + ~1.2 h fixed) | ~3.8 h, ~$3.5 |
| teacher scores the distillation corpus (GM-456: 23,798 queries + 37,307 node texts) | GM-730 RR teacher $0.324 | ~$0.3-0.5 |
| student grid + final (30-100 MB int8 student, at most CRE size) | GM-737 total $2.141 | <= ~$2.1 |
| conditional QAT | `gm730-rr-qat` $0.5099 | ~$0.5 |
| **total** | | **~$10.3**; suggested cap $14, hard stop $16 |

The December ledger stood at $4.53 of $50 when GM-737 closed; re-read
`cost.json` sums before step 2. A 7B teacher (nomic-embed-code) cannot be
fine-tuned on g5 within the month: 51.6x CRE's compute puts a 2-config grid
near 50 h (~$46). If nomic wins the screen, step 2 would distil it
zero-shot or with a short LoRA, which is a different design (Q5).

## 8. Edit map for the measure slice

Prerequisite: `release-4.37.0` does not contain GM-737/738/759 (34 commits on
`main` only, including the CRE-ft variant rows in `eval/embedding/variants.toml`,
`gm737/run_measure.sh`, the data-root move to `$GMESH_DATA`). Merge `main`
into `release-4.37.0` (or this branch) before the code slice. Line numbers
below are on `main`.

| file | change |
|---|---|
| `eval/embedding/gm763/screen.py` (new) | subcommands `prep` (laptop: per corpus, node ids and structured texts from `<work>/<corpus>.sqlite` via the `SELECT id, language, docComment, signature, filePath FROM nodes ORDER BY id` loop of `rerank_eval.Corpus.__init__`; `form_text` at `gm423_token_lengths.py:216`; FIT queries via `rerank_eval.load_queries` `:194` / `held_out` `:190`; C2, C3), `encode` (laptop or GPU: model, prompt, last-token pooling, left padding, bf16 on CUDA / fp32 on CPU, C0, ETA gate, checkpoint per corpus), `score` (laptop: cosine top-100, writes `runs/<arm>/<corpus>/{manifest.json,node_ids.txt,rankings.jsonl}` with FIT `queryIds` only; C1; metrics of section 5 with `pooled_mean` `:279`, `bootstrap` `:305`, `fit_floors` `:328`, `hit10` `:384`, `rr` `:387`, `gm434` `:446`; go rule of section 4; `report.json` + `summary.txt`) |
| `eval/embedding/gm763/requirements.in`, `requirements-linux-cu121.txt` (new) | transformers >= 4.51.0 pinned to an exact version read at slice time, torch for CUDA; laptop variant keeps torch 2.2.2 (M1) |
| `eval/gpu/jobs/gm763-teacher-screen.toml` (new, shaped as `gm730-rr-teacher.toml`) | one step per teacher arm, `device = "cuda"`, `max_minutes = 90`, data: `$GMESH_DATA/gm763/prep/*`, HF snapshots pinned to the section 1 revisions |
| `eval/embedding/gm763/test_gm763_screen.py` (new) | pins: held-out rows never reach encode or metrics; last-token pooling equals the card function under left and right padding; ranker parity on a 3-node fixture; G1-G4 decisions on synthetic deltas, including the borderline case |
| `eval/embedding/variants.toml` | informational rows for the teacher arms, so later tools can read the runs (no Rust embed-eval support for last-token pooling is added: `core/src/embedding/model.rs` `Pooling` has only `Mean` and `Cls`) |

Read, do not change: `rerank_eval.py`, `gm423_token_lengths.py`,
`gm730/score_teacher.py` (job shape, ETA gate), `eval/gpu/gpu_train.py`.
Cross-file facts: g-mesh `find_references(form_text)` returned only its own
file (Python semantic tier `absent`), so the importers came from grep:
`gm441_rerank.py`, `gm455/gm462_token_lengths.py`, `gm462_ce_enriched.py`,
`gm462_ce_text.py`, `gm464_ce_structured.py`, `gm423_text_fixture.py`.

Suggested slices: S2 code (edit map above), S3 verify, S4 measure (one
background script: prep -> GPU job -> score -> report).

## 9. Must confirm

- M1: a transformers >= 4.51.0 release that installs on torch 2.2.2 x86_64
  macOS (laptop route only).
- M2: loading the fp32 nomic safetensors directly as bf16 on a g5.2xlarge
  (32 GB host RAM) without materialising fp32 in RAM.
- M3: Qwen3 tokenizer appends the end token the last-token pooling reads
  (C0 covers it).
- M4: C1 passes before any teacher number is read.

## 10. Owner questions

- **Q1 where to run.** (a) GPU job for both teachers, ~$1-1.5 (Recommended):
  both candidates measured in about an hour; ships eval texts to the AWS
  account. (b) Laptop, Qwen3-0.6B only, $0, 3-18 h: no nomic, no C4.
- **Q2 add Qwen3-Embedding-4B** as a GPU arm (+~$0.3): shows whether size
  helps within one family; step 2 for 4B would cost about 6-7x the 0.6B
  fine-tune.
- **Q3 shipping corpora.** The GPU route uploads node texts of g-mesh and
  task-tracker-mcp (own repos) with the four public corpora. Acceptable?
- **Q4 borderline outcome.** If G1's point clears +3 but its lower bound does
  not: stop (Recommended, the rule as set), or allow a one-config LoRA
  fine-tune probe of the teacher (~$2) before deciding.
- **Q5 if nomic-embed-code wins** but cannot be fine-tuned within budget:
  distil it zero-shot (new design), or stop.
