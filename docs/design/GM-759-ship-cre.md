# GM-759: ship the GM-737 fine-tuned CodeRankEmbed int8 as the default embedder (design)

Design slice GM-759/S1, 2026-12-03, branch `feat/GM-759-ship-cre` off
`release-4.36.0` (49996d50). Model: `gm737-cre-full-int8sq-structured`
(`eval/embedding/variants.toml:615`), the GM-737 GO arm
(`docs/results/gm-737-cre-finetune.md`). Precedent followed where it fits:
GM-741 (`docs/design/GM-741-qat-reranker.md`, ADR 0044), which made the
reranker a pinned, selectable variant with an `UNPUBLISHED` stand-in rule.

## 0. Summary

- **What ships.** A second pinned embedding variant, `g-mesh-coderankembed-ft`
  (CRE-ft int8, 139,242,905 B), beside today's `jina-embeddings-v2-base-code`
  int8. Each variant carries its pins (repo, commit, two files' size and
  sha256), its encoder spec (pooling, dimension, max tokens), its query
  prefix, its `embeddingVersion` tag, its similarity floors and its rerank
  blend betas. CRE-ft becomes the default once its Hugging Face pins exist;
  until then jina stands in exactly as `qat` does for the reranker.
- **Core gaps are small.** `EncoderSpec` already supports CLS pooling, 768
  wide, 1024 tokens and no `token_type_ids`; the CRE graph already ran
  through `EmbeddingModel::load_with_target` under the shipped `ort`
  (GM-737's whole eval). What is eval-only today: the query prefix
  (`cli/embed_eval.rs:1144`) and the per-variant spec
  (`embed_eval/config.rs:294`). Production hard-wires `EncoderSpec::production()`
  (`pipeline.rs:238`) and has no prefix.
- **Two calibrations do not carry over.** CRE's cosine scale is much lower:
  its fitted floors on eval v2 are 0.38 / 0.41 / 0.42 / 0.39
  (go / python / rust / typescript) against jina's 0.51 / 0.47 / 0.57 / 0.46
  in the same report (`gm737/measure/report-ga.json`, `arms.*.floors.floors`).
  Shipping CRE under jina's floors would make `search_code` say "no match"
  on most pages. The rerank blend `logit + beta * cosine` (beta 40 for `l6`,
  5 for `qat`) was fitted on jina cosines too. Both are re-fitted per
  embedder (D5).
- **Index migration** already works by `embeddingVersion`: backfill re-embeds
  every row whose tag differs, on the next daemon start. One defect blocks a
  model change: the vector scan (`graph/search.rs:36-39`) does not filter by
  version, so during the re-embed a CRE query vector is compared with jina
  document vectors. The scan gets a version filter (D4).
- **Latency.** The embedding-only query cost is 18.7 vs 8.3 ms. On the
  product path that is about +10 ms on a ~500 ms rerank-on `search_code`
  (GM-741 S15 p50) and on a ~111 ms rerank-off one. Section 4 pre-registers a
  real-daemon A/B and the owner picks the threshold (D7).
- **Rollback** is a setting, not a release: `G_MESH_EMBED_MODEL` or the
  project's existing `[embedding] model` names jina; jina's directory is
  never touched, so no download. It costs a re-embed of the project.

## 1. Distribution and pinning

### 1.1 Today

| item | value | where |
|---|---|---|
| repo / commit | `jinaai/jina-embeddings-v2-base-code` @ `516f4baf13dec4ddddda8631e019b5737c8bc250` | `cli/model.rs:76,84` |
| `onnx/model_quantized.onnx` -> `model.onnx` | 161,895,621 B, sha256 `ed45870251c9f0cf656e78aab0d37a23489066df8a222bb1c8caf8a45f2cb16d` | `embedding/model.rs:92-102` |
| `tokenizer.json` | 2,561,316 B, sha256 `b01c78a902aa4facb2f47f95449f48e2f7bbfea5d2472ee2f6ce92323c6f86e5` | `cli/model.rs:193-213` (`FILES`) |
| directory | `$G_MESH_MODEL_DIR`, else `~/.g-mesh/models/<[embedding] model>` | `model.rs:1073`, `config/embedding.rs:166-182` |
| sources | `G_MESH_MODEL_BASE_URL` flat mirror first (embedding files at the root, `flat_prefix: ""`), then Hugging Face `resolve/<commit>/<path>` | `cli/model.rs:97-149` |
| shell fallback | `core/scripts/fetch-embedding-model.sh:36-38` pins the same repo/commit; a test reads it (`cli/model.rs:1040,1218-1249`) | |

`model fetch` streams, hashes and renames only on a sha256 match; a file of
the wrong size is re-fetched. The daemon checks only the size of the default
model's `model.onnx` (`check_default_weights`, `model.rs:141-157`).

### 1.2 The new model (computed in this slice with `shasum -a 256` and `stat`)

Source dir: `.data/g-mesh/g-mesh-data/gm730/models/gm737-cre-full-int8sq-structured@184da66b82c54055/`,
identical to the Q1 quant output `gm737/measure/quant/q1/coderankembed-int8-sq-s7/`.

| file | size B | sha256 | shipped |
|---|---|---|---|
| `model.onnx` (int8, R1 s7, alpha 0.7) | 139,242,905 | `184da66b82c540557127b6f2e581a7182cbaa2532ee6f4f3f6fa940c787617c1` | yes, as `model.onnx` |
| `tokenizer.json` | 711,649 | `91f1def9b9391fdabe028cd3f3fcc4efd34e5d1f08c3bf2de513ebb5911a1854` | yes; byte-identical to upstream CRE @ `3c4b608` |
| `EXPORT.json` (quant provenance) | 1,824 | `9b3e1a938636037e774fca5c51ece6c464382e3aa482a366851622ec69a75329` | no (repo only) |
| fp32 `model.onnx` (`gm737-cre-full-fp32-structured@35731b32…`) | 548,110,535 | `35731b32fde68edc7086fe0fe68b498ba14c5a95bd432b6fb5595d7eedcd43e6` | no (repo only: re-quantisation) |
| upstream `config.json` | 1,525 | `5ff856a41d0f53ef2d74520627d464bd75c2efd8f26f381bd528654895c29b6c` | no |

Both shipped hashes equal the `# gm730 pins` line above the variant row
(`variants.toml:613`). Provenance chain (from `EXPORT.json`): upstream
`nomic-ai/CodeRankEmbed` @ `3c4b60807d71f79b43f3c4363786d9493691f8b1`
(safetensors `827529bc…`) -> GM-737 final run `full-lr1e-5-a0`, epoch 1
(params sha256 `14eb6aec…`, `gpu-runs/gm737-cre-final-9abed6e5ca11-20261202T2255`)
-> fp32 ONNX opset 17, rotary tables pre-built to 2048 positions -> smoothing
alpha 0.7 + `quantize_dynamic` (QInt8, per-channel, reduce_range) on the laptop.
The instance's own int8 (`e95d8984…`) is **not** the shipped one.

### 1.3 Hosting (D1)

No upstream ONNX exists, so g-mesh must host this file. Proposed layout of
`<hf-org>/g-mesh-coderankembed-ft` (same org as GM-741's reranker repo, owner
action A1 there is still open: `rerank.rs:81` reads `UNPUBLISHED-hf-org`):

| path in the repo | source | read by g-mesh |
|---|---|---|
| `onnx/model_int8.onnx` | int8 above | yes -> `model.onnx` |
| `tokenizer.json` | above | yes |
| `onnx/model.onnx` | fp32 above | no |
| `onnx/EXPORT.json` | quant provenance | no |
| `config.json` | upstream | no |
| `README.md` | model card: base model + commit, fine-tune recipe (GM-737 config), data (GM-456, section 5), eval v2 numbers, quant recipe, sha256s, **CLS pooling and the mandatory query prefix** | no |
| `LICENSE` | MIT text with upstream attribution + Apache-2.0 notice for the base model (section 5) | no |

g-mesh pins the upload's **commit hash** and the two files' size and sha256
(above). Until the upload, repo and commit are `UNPUBLISHED` placeholders
and the stand-in rule (section 3.3) keeps every user on jina.

**Directory.** `~/.g-mesh/models/g-mesh-coderankembed-ft/`, a new directory, so
jina's stays untouched (rollback without download, as GM-741 D1a). Flat
mirror: `<base>/g-mesh-coderankembed-ft/model.onnx`. jina keeps the root of
the mirror (`flat_prefix: ""`) so existing mirrors keep working.

| option (D1) | benefit | risk |
|---|---|---|
| **a. Own HF repo in the GM-741 org, commit-pinned (Recommended)** | Same download path, mirror shape and pinning as both shipped models; HF serves LFS with `x-linked-etag` for an independent sha check | Owner must create the org and upload (blocks the default flip, not the code) |
| b. GitHub release asset of g-mesh (flat, 140 MB < 2 GB limit) | No third-party account; tied to the g-mesh release | g-mesh becomes the origin of weights (`cli/model.rs:89-95` deliberately avoids that); no commit pin, an asset can be replaced under the same URL (sha still guards) |
| c. Both: HF primary, release asset as the flat mirror | Availability | Two uploads per model change |

## 2. Core changes

| need | today in core | change |
|---|---|---|
| CLS pooling | `Pooling::Cls` exists, tested (`model.rs:225-232`, test `cls_pooling_takes_the_first_position_only`); production always `Mean` (`EncoderSpec::production`, `model.rs:250-264`, used by `pipeline.rs:238`) | spec comes from the variant: `EmbedVariant::spec()`; `production()` stays jina's spec (eval `parity` and tests read it) |
| query prefix `"Represent this query for searching relevant code: "` | none; eval-only at `cli/embed_eval.rs:1144` (`base.query_prefix`) | `EmbeddingPipeline::embed_query` (`pipeline.rs:388-397`) prepends the loaded variant's prefix. This covers both callers: `search_code::handle` (`search_code.rs:321`) and `QueryCtx::resolve_lazily{,_off_worker}` (`mcp/context.rs:58,80`, `find_definition`'s semantic rung, which embeds a *name*). Documents get no prefix (CRE card: none; eval `document_prefix` empty), so `apply`/`compute` and the cache key are unchanged |
| max tokens 1024 | `DEFAULT_MAX_SEQUENCE_LENGTH` 1024 (`model.rs:213`) | same value; CRE's rotary table covers 2048 (`EXPORT.json` `rotary_positions`), so 1024 is inside the traced range. The tokenizer's own `truncation.max_length` 512 and padding block are overridden by the loader (`model.rs:706-712`) |
| dimension | `EMBEDDING_DIM` 768 (`model.rs:172`), 19 refs in 11 files | CRE `n_embd` 768 (upstream `config.json`): **no change**, no storage or cache width change |
| `token_type_ids` | spec flag | false for both (CRE export inputs: `input_ids`, `attention_mask`) |
| pad id | `token_to_id("<pad>")` falls back to 0 (`model.rs:713`) | read the tokenizer's padding token (CRE: `[PAD]` = 0, jina `<pad>`); same value for both today, so behaviour-neutral, but no longer correct by coincidence |
| NomicBert ops under the shipped runtime | `ort = "=2.0.0-rc.9"` (`core/Cargo.toml:117`), whose `ort-sys` build pins ONNX Runtime **1.20.0** (`ort-sys-2.0.0-rc.9/build.rs:7`, read in this slice) | none. The int8 graph (60 MatMulInteger, 48 DynamicQuantizeLinear, 2 quantised Gather, rotary as pre-built cos/sin sliced by length, opset 17) was quantised with Python ORT 1.19.2 and **run by the Rust loader under 1.20.0** for every GM-737 v2 number and the C-P2 laptop check. Verified on macOS x86_64 only (this laptop); other platforms are must-confirm M3 |
| weights check | `check_default_weights` size check for the default only (`model.rs:141-157`, callers `pipeline.rs:225` `build` and `:376` `loadable_files`, g-mesh `find_references`) | per variant: size of its pinned `model.onnx`; a directory holding the *other* variant's file (by size) is refused with a message naming both |
| `embeddingVersion` | `<name>+int8+structured` for the default, `<name>+structured` otherwise (`model.rs:125-131`) | per variant tag: jina keeps `jina-embeddings-v2-base-code+int8+structured` **byte-identical** (no re-embed for anyone who stays on jina); CRE `g-mesh-coderankembed-ft+int8sq+structured` |
| cache fingerprint | `fingerprint_record` (`cache.rs:128-136`) hashes both files' sha256 + max len + dim + epoch + ort + tokenizers; pooling is implied by `PIPELINE_EPOCH`'s doc ("mean pooling") | append `pooling=cls` **only** for a CLS spec, so jina's fingerprint (and every cached jina vector) is unchanged, and the "vector is a pure function of fingerprint and text" invariant (`cache.rs:9-14`) holds even for a custom model name pointing at CRE files with mean pooling |
| floors | one table, jina's (`mcp/similarity.rs:280-301`), callers `below_floor` (`:350`), `find_definition::by_semantic_neighbours` (`find_definition.rs:957`), eval `floor_parity` (g-mesh `find_callers mcp::similarity::floor`) | per variant (D5) |
| rerank beta | per rerank variant (`rerank.rs:79-103`, read at `:802`) | per (embed variant, rerank variant) (D5) |

### 2.1 The variant table

One `EmbedVariant` enum (`jina`, `cre`) and one `EmbedVariantSpec` per entry,
shaped like `rerank::VariantSpec`:

```text
name / dir_name     "g-mesh-coderankembed-ft"   | "jina-embeddings-v2-base-code"
repo, revision      UNPUBLISHED placeholders     | jinaai/... @ 516f4baf...
onnx_remote_path    "onnx/model_int8.onnx"       | "onnx/model_quantized.onnx"
onnx size, sha256   139242905, 184da66b...       | 161895621, ed458702...
tokenizer size, sha 711649, 91f1def9...          | 2561316, b01c78a9...
weights_tag         "int8sq"                     | "int8"
spec                Cls, 768, 1024, no tti       | Mean, 768, 1024, no tti
query_prefix        "Represent this query for searching relevant code: " | ""
floors              FITTED in measure (D5)       | go .57 py .59 rust .57 ts .53, default .53
rerank betas        {l6: FITTED, qat: FITTED}    | {l6: 40, qat: 5}
```

A configured name that is no variant keeps today's behaviour for a custom
model: `EncoderSpec::production()`, no pins, tag `<name>+structured`, jina's
floors and betas.

### 2.2 Selection (D2)

Resolution, first hit wins: `G_MESH_EMBED_MODEL` (new knob, `Kind::User`),
then the project's `[embedding] model` (exists, `config/mod.rs:124-135`), then
`EmbedVariant::DEFAULT`. Unknown env value: one log line naming the accepted
values, then the default (as `select_variant`, `config/embedding.rs:123-148`).
`DEFAULT_MODEL_NAME` (`model.rs:216`, 12 refs in 8 files, g-mesh
`find_references`) becomes CRE's name when the pins are real; until then
`EmbedVariant::DEFAULT` is jina, as `RerankVariant::DEFAULT` is `l6`.

`model fetch` (`cli/model.rs:433-463`) fetches the *resolved* variant into its
directory instead of always `FILES`; `fetch_refusal` (`:384-404`) refuses only
a name that is no variant. `model status` (`:577-640`) reports the resolved
variant and, when it stands in, says so.

## 3. Index migration

### 3.1 What happens to an existing jina-int8 index

1. The user upgrades and runs `g-mesh model fetch` (installer advice text
   changes, `scripts/install.sh:843-846`, `install.ps1:645-647`). It fetches CRE
   into `~/.g-mesh/models/g-mesh-coderankembed-ft/`; jina's directory stays.
2. Daemon start: the pipeline resolves `cre`, its `version` is the CRE tag.
   `backfill::run` counts every node whose `embeddingVersion` differs
   (`embed_row.rs:105-113`) and re-embeds all of them, tier by tier (public
   first), overwriting rows in place (`vectors.rs:90-95`). `language_swap`
   applies the same rule on a reindex (`language_swap.rs:420`). No schema
   change, no reindex, no `PIPELINE_EPOCH` bump.
3. Cost: one full embed pass. g-mesh's own index (6,774 nodes) took 461 s at
   load 5-7 in the GM-737 cost pass. The machine-wide cache misses for every
   text (new fingerprint), except texts already embedded by CRE in another
   project or worktree on the same machine.
4. During the pass `IndexingStatus` is in `Embedding`; `search_code` waits up
   to `SEARCH_EMBEDDING_WAIT` then answers a `partial` page with no floor
   verdict (`search_code.rs:304-312`), as on a cold start today.

### 3.2 Mixed vectors (D4)

Today `graph::search::by_vector` (`graph/search.rs:25-59`; its one caller
`search_code::search`, which serves `search_code` and
`find_definition::by_semantic_neighbours`, g-mesh `find_callers`) and
`hits_by_id` (`:63-95`, caller `search_code::rows_by_id`) scan **every**
`vectors` row. During the re-embed that compares a CRE query with jina
document vectors: cosines from two unrelated spaces, ranked together. The
partial-page note would hide nothing: wrong rows would rank above right ones.

| option | benefit | risk |
|---|---|---|
| **a. Filter both scans and `count_embedded_nodes` (`vectors.rs:157-163`) by `v.embeddingVersion = <pipeline version>` (Recommended)** | A partial page holds only comparable rows, public symbols first; the existing partial-cursor guard (stored count changed) keeps working on the filtered count; also protects against any future weight change | Mid-migration pages are smaller than before the upgrade (only re-embedded rows); one more parameter on two hot queries (an indexed `TEXT` equality, cheap next to `vec_distance_cosine`) |
| b. No filter | No code | Wrong rankings for the whole re-embed window on every upgraded project |
| c. Keep jina vectors serving until the CRE pass completes, then swap | No degraded window | Schema change (second vector set), double disk, the daemon must load both models during the pass |

### 3.3 Upgrader who does not fetch (D3)

| option | benefit | risk |
|---|---|---|
| **a. A default `cre` whose directory lacks a file falls back to jina if jina's directory holds both pinned files; one log line; `g-mesh status` says so (Recommended)** | Nobody loses semantic search on upgrade; the jina index stays valid (same tag), so no re-embed until they fetch | The user may run the old model unnoticed beyond status and the log |
| b. No fallback | Simplest | `search_code` is "not available" for every upgrader until they fetch |

As ADR 0044: an explicit choice (`G_MESH_EMBED_MODEL` or project config)
never falls back; `G_MESH_MODEL_DIR` applies only to the variant selected and
loaded; an unpublished `cre` always stands in with jina (and its floors,
betas and tag). The resolution happens once, at `EmbeddingPipeline::build`
(`pipeline.rs:225-244`), from files present (a stat), so `version`,
`text_rule`, floors and beta all follow the variant actually loaded.

### 3.4 User-visible behaviour

- `search_code` scores shown are CRE cosines: lower numbers for equally good
  matches (floors ~0.4 instead of ~0.55). The floor values are not on the
  wire (`similarity.rs:21-30`), so only the scores move.
- One re-embed per project after fetch; `g-mesh status` shows the embedding
  progress as on a first index.
- Disk: +140 MB under `~/.g-mesh/models/` while jina is kept.
- Indexing pass time 1.07x, daemon RSS 0.84x (GM-737 costs).

## 4. End-to-end latency plan (measure slice)

**Question.** Does CRE's 2.25x query embed cost show on the product path?

**Driver.** `eval/embedding/gm464_latency.py` (GM-464/GM-741 S15 shape), extended
with arms that select the embedder by `G_MESH_EMBED_MODEL`: real `g-mesh
mcp-shim` over stdio, per-project daemon, g-mesh's own index, NQ = 30
queries, one untimed warm-up pass, 3 timed passes, fresh daemon per arm.

**Arms** (one release binary of this branch, CRE from a local directory via
`G_MESH_MODEL_DIR` while unpublished):

| arm | embedder | rerank |
|---|---|---|
| `jina` | jina | `l6`, beta 40 |
| `cre` | cre | `l6`, CRE-fitted beta |
| `jina-off`, `cre-off` | as above | `G_MESH_RERANK=off` (isolates the embedder) |

Order `jina cre cre jina jina cre jina-off cre-off cre-off jina-off`.
Each embedder has its **own** `G_MESH_HOME` (`H`), pre-indexed and fully
embedded before any timing (otherwise the first CRE arm would time a
re-embed); the driver asserts `index.phase == ready` and the vector count
equals the candidate count before timing.

**Quiet machine.** Load gate 1-min load < 4 held 30 s before each arm (cap
3 h, `GATE_STRICT=1`: raise rather than measure past it), whole run under
`caffeinate -i -s`, `pmset -g therm` at start and end. Per arm: `uptime`
before/after, the driver under `/usr/bin/time -p` (`user` near 0 against
`real` means waiting), daemon CPU s / wall s, daemon RSS after warm-up and
each pass.

**Recorded per arm:** p50, p95, first-call ms (model load), RSS max.
**Controls:** rerank-on arms reorder 90/90 pages, off arms 0/90; the top-1
row differs between `jina` and `cre` on > 0 queries (else the arms ran the
same model); the daemon log names the loaded variant in each arm.

**Expected.** Query embed +10.4 ms (18.68 - 8.31, eval harness, prefix
included: `embed_eval.rs:1144`). On GM-741's numbers that is +2% on the
rerank-on p50 (~500 ms) and +9% on the rerank-off p50 (111 ms).

**Go / keep-jina threshold: owner decision D7.**

| option | rule (pooled over arms) | benefit | risk |
|---|---|---|---|
| **a. Relative on the shipped path, absolute off it (Recommended)** | rerank-on: `cre` p50 <= `jina` p50 x 1.10 and p95 <= `jina` p95 x 1.10; rerank-off: `cre` p50 <= `jina` p50 + 25 ms; RSS max `cre` <= `jina` + 10 MB; first call <= `jina` + 1 s | Same +10% as GM-741 on what users run; the off rule tolerates the known +10 ms with 2.4x headroom but catches a pathology (prefix tokenisation, session options); RSS and load guard the cold path | +25 ms is a judgement, not derived; a noisy machine can fail the off rule |
| b. Relative everywhere, +10% | as GM-741 | One rule | Rerank-off expects ~+9%: a coin flip on noise, not on the model |
| c. Report only | Ship on GM-737's GO | No new gate | A real end-to-end regression would go unnoticed |

A failure with the gate open in every arm is a finding (keep jina as
default, ship the variant opt-in if the owner says so); with the gate not
held in every arm, the run repeats once. The same quiet window also re-runs
the GM-737 pass-time cost (M12 caveat) if the owner wants it literally
honoured (D9).

## 5. Licence and provenance

### 5.1 CodeRankEmbed (read from the pinned snapshot, `gm703/hf/.../snapshots/3c4b6080…`)

- `README.md` (sha256 `69a6d76a2b533dd0f293b5d1b33a5b433201af38cf48c887b8ec795b641849a0`)
  front matter: `license: mit`, `base_model: Snowflake/snowflake-arctic-embed-m-long`.
  Training: contrastive InfoNCE on CoRNStack (21M examples, curated by the
  authors); the card names no licence for CoRNStack.
- **There is no `LICENSE` file in the snapshot** (the 14 entries listed in
  this slice: config, code, tokenizer, vocab, pooling, README, safetensors).
  MIT requires the copyright and permission notice in copies; the repo
  carries no copyright line, so the attribution text is an owner action (A2).
- Base model: Apache-2.0 per GM-703 (from its card, 2026-11-20; not
  re-fetched here). A derivative needs the licence text and a notice of
  changes; a `NOTICE` file of the base, if any, must be carried (must-confirm M8).
- jina: Apache-2.0 (README.md:280), unchanged.

### 5.2 Training data

- **GM-456 queries** (Claude-generated through headless Claude Code on the
  subscription; GM-741 design 2.3). The GM-741 A4 pause is lifted, owner
  2026-12-02, verbatim: "Да, снять паузу с обеих" (GM-737 design 1). Shipping
  CRE-ft as the default distributes a model trained on them to every user,
  the same question GM-741 2.3 left open. **If a hard ban comes:** (1) flip
  `EmbedVariant::DEFAULT` back to jina and withdraw the HF repo: one release,
  users re-embed once, no download; (2) rework = regenerate the queries
  through an API key under the Commercial Terms and re-run GM-737's pipeline
  (GPU $2.14 last time), then re-pin.
- **Code corpora:** GM-456 admitted MIT / Apache-2.0 / BSD repos only; the
  published repo holds weights, no windows or code.

### 5.3 Owner actions before publishing

- [ ] A1. HF org (shared with GM-741's A1).
- [ ] A2. MIT attribution wording for `LICENSE`, plus the Apache-2.0 notice of the base.
- [ ] A3. CoRNStack terms: decide whether they matter for redistributing weights (not checked here).
- [ ] A4. Accept the GM-456 risk for a default model (5.2).
- [ ] A5. Upload the files of 1.3, report the commit; an agent never publishes.

## 6. Rollback to jina int8

- **Per user, no release:** `G_MESH_EMBED_MODEL=jina-embeddings-v2-base-code`
  (machine-wide) or `[embedding] model = "jina-embeddings-v2-base-code"` in a
  project's config; restart the daemon. jina's files are where they were; the
  project re-embeds once with jina (cache hits for every text jina embedded
  before, until LRU evicted it). Floors, betas and tag are jina's exactly.
- **For everyone:** a release that sets `EmbedVariant::DEFAULT` back to jina.
  Users who never fetched CRE never left jina (fallback, 3.3).
- **Retiring jina** is a later task, after one release with no regression
  report, as GM-741 plans for `l6`.

## 7. Edit map

### Change

| file:lines | symbol | change |
|---|---|---|
| `core/src/embedding/model.rs:86-131` | `DEFAULT_ONNX_*`, `DEFAULT_WEIGHTS_TAG`, `embedding_version` | move into `EmbedVariant`/`EmbedVariantSpec` (new, this file or `embedding/variant.rs`); `embedding_version(name)` resolves through the table, jina's tag byte-identical |
| `model.rs:141-157` | `check_default_weights` | `check_variant_weights(dir, variant)`; message names the variant whose file was found |
| `model.rs:213-216` | `DEFAULT_MODEL_NAME` | = `EmbedVariant::DEFAULT.name()` |
| `model.rs:250-264` | `EncoderSpec::production` | unchanged (jina's); new `EmbedVariant::spec()` |
| `model.rs:713` | `pad_id` | the tokenizer's padding token |
| `core/src/embedding/pipeline.rs:116-122,196-244` | `ModelSettings`, `EmbeddingPipeline`, `build` | resolve the variant (env > project > default, fallback 3.3); store it; loader uses its spec and weights check |
| `pipeline.rs:376-378` | `loadable_files` | the variant's check |
| `pipeline.rs:388-397` | `embed_query` | prepend `variant.query_prefix` |
| `pipeline.rs:738-743` | `identify` | pass the spec's pooling to `cache::fingerprint` |
| new accessor | `EmbeddingPipeline::variant()` | for floors and beta |
| `core/src/embedding/cache.rs:123-136` | `fingerprint`, `fingerprint_record` | `pooling=cls` line for CLS only |
| `core/src/graph/search.rs:25-95` | `by_vector`, `hits_by_id` | `version` parameter, `WHERE v.embeddingVersion = ?` |
| `core/src/storage/vectors.rs:157-163` | `count_embedded_nodes` | same filter |
| `core/src/mcp/search_code.rs:261,313-374,605` | `search`, `handle`, `rows_by_id` | pass the pipeline's version; floors from `embedding.variant()` |
| `core/src/mcp/similarity.rs:280-301,350` | `floor`, `DEFAULT_FLOOR`, `below_floor`, `verdict` | `floor(variant, language)`; per-variant default = its lowest measured |
| `core/src/mcp/find_definition.rs:924-960` | `by_semantic_neighbours` | floor by variant |
| `core/src/embedding/rerank.rs:52-103,149-160,802` | `VariantSpec.beta`, `RerankVariant::beta` | beta per embed variant |
| `core/src/config/embedding.rs:27-47` | `embedding_settings` | env knob, variant resolution |
| `core/src/knobs.rs:54` area | new `EMBED_MODEL` | `G_MESH_EMBED_MODEL` |
| `core/src/cli/model.rs:76-84,193-213,384-463,577-640` | `MODEL_REPO`, `MODEL_REVISION`, `FILES`, `fetch_refusal`, `fetch`, `status` | `embed_files_of(variant)` like `rerank_files_of`; fetch/status the resolved variant; `check_published` refusal |
| `core/scripts/fetch-embedding-model.sh:23-54` | shell fetcher | a `cre` mode with the new pins, or explicit "jina only" (D2 follow-up; the test at `cli/model.rs:1218-1249` must keep passing) |
| `core/src/cli/embed_eval.rs:1525,1805` | `floor_parity`, `parity` | per-variant floors / spec |
| `scripts/install.sh:843-846`, `scripts/install.ps1:645-647`, `README.md:230-330,1269` | text | new model, re-fetch advice, licence line |
| `docs/adr/0045-embedding-model-variant.md` (new) | ADR | supersedes in part ADR 0011 (which weights) and ADR 0012 (floor table) |

### Read (do not change)

`backfill.rs` (version rule already right), `storage/embed_row.rs:105-140`,
`storage/language_swap.rs:384-420`, `embed_eval/config.rs:187,294` (eval
variant model, reused as the reference for the table values).

### Eval scripts (measure slice)

`gm697_floor_refit.py` on the CRE run (name floors); `gm461_learned_verdict.py
--tune-beta-on-fit` with the CRE run as the embedding base for `l6` and `qat`
(must-confirm M5: whether it takes a non-jina embedding run without change);
`gm464_latency.py` embedder arms (section 4).

## 8. Behaviours the tests slice must pin (8 controls)

| # | behaviour | test shape | control (revert the code) |
|---|---|---|---|
| B1 | a `cre` pipeline loads with CLS / 768 / 1024 / no tti; jina with mean | `with_loader`-style loader capturing the spec | `build` passes `EncoderSpec::production()` |
| B2 | `embed_query` prepends CRE's prefix, nothing for jina; `apply` never prefixes | `FakeEmbedder` records the text it got | drop the prefix in `embed_query` |
| B3 | tags: jina's is exactly `jina-embeddings-v2-base-code+int8+structured`, CRE's differs; a jina row is a backfill candidate under `cre` | string equality + `count_candidates` | `embedding_version` ignores the variant |
| B4 | under `cre`, a jina-tagged vector nearer the query never appears in `search_code` or the `find_definition` rung, and `count_embedded_nodes` excludes it | two rows, two tags | remove the `WHERE` in `by_vector` |
| B5 | default `cre` absent + jina present -> jina loads, jina tag, one log line; explicit `cre` absent -> unavailable; unpublished `cre` -> jina stands in | temp dirs, `pretend_published` analogue | drop the fallback branch |
| B6 | the verdict and the semantic rung use the loaded variant's floors | a score between the two tables' floors | `floor` ignores the variant |
| B7 | the blend uses the (embed, rerank) beta | fake scorer, order differs between betas | `beta` ignores the embed variant |
| B8 | jina's cache fingerprint is byte-identical to today's (golden hex computed by the test slice from today's code, never written from memory); CRE's includes `pooling=cls` | `fingerprint_record` | drop the pooling line (then the CRE/mean collision test fails) |

Also pinned, without a separate control: `model fetch` fetches the resolved
variant into its own directory and refuses a directory holding the other
variant; the pad id comes from the tokenizer; an unknown
`G_MESH_EMBED_MODEL` logs one line and gives the default. Ignored
real-weight tests (`model.rs:1236-1360`) gain a CRE twin
(`a_natural_language_query_is_closer_to_the_code_it_describes` with the
prefix) for the local heavy profile.

## 9. Must-confirm

| id | item | when |
|---|---|---|
| M1 | HF commit after the upload; re-hash the downloaded files against 1.2 | after A5, before the default flip |
| M2 | CRE name-query floors (GM-697 method: mechanical fit half, 3% quantile) and the held-out misled / CW rates | measure |
| M3 | Rust vectors on macOS aarch64, Linux x86_64/aarch64, Windows x86_64 match the macOS x86_64 vectors (cosine >= 0.9999 on ~20 texts incl. a 1024-token one) | measure (local heavy test; CI has no weights) |
| M4 | the shipped-stack go rule (D6) on eval v2 held-out | measure |
| M5 | `gm461_learned_verdict.py` / `gm700_rust_pairs.py` accept a CRE embedding run | measure, first step |
| M6 | betas for (cre, l6) and (cre, qat) fitted on FIT, interior of the grid | measure |
| M7 | the latency run (section 4) under the chosen threshold | measure |
| M8 | base model `NOTICE`/licence file at its pinned revision | before A5 |
| M9 | `G_MESH_MODEL_DIR` users: a directory holding jina files under a `cre` default is refused with a clear message, not silently re-embedded | tests slice |
| M10 | re-embed time on the largest benchmark corpus, to state in the release notes | measure |

## 10. Owner decisions

| id | question | options (recommended first) |
|---|---|---|
| D1 | hosting | **a. own HF repo in the GM-741 org, commit-pinned (Recommended)** / b. GitHub release asset / c. both; benefit and risk of each in the D1 table of 1.3 |
| D2 | selection and rollback scope | **a. `G_MESH_EMBED_MODEL` + existing project `[embedding] model` (Recommended)**: machine-wide and per-project rollback, no new config table; risk: env is not persistent for an editor-started daemon. / b. also a global `[embedding] model` in `~/.g-mesh/config.toml`: persistent machine-wide; risk: a third source to order and test. / c. project config only: no new knob; risk: rollback is per project, one edit per repo |
| D3 | upgrader without fetch | **a. fall back to jina (Recommended)** / b. none; benefit and risk in 3.3 |
| D4 | mixed vectors during re-embed | **a. filter by `embeddingVersion` (Recommended)** / b. none / c. dual vector sets; benefit and risk in 3.2 |
| D5 | calibrations | **a. re-fit per embedder: name floors (GM-697 method) and (embed, rerank) betas on FIT (Recommended)**: the verdict and the blend keep their meaning; risk: more pinned constants, fitted on v2 only. / b. reuse jina's floors and betas: no work; risk: "no match" on most CRE pages (CRE fitted floors are 0.09-0.15 lower), and the cosine dominates or vanishes in the blend |
| D6 | does the shipped stack need its own gate? | **a. yes: CRE + its beta + its floors vs today's stack (jina, `l6` beta 40, shipped floors), eval v2 held-out, paired bootstrap seed 759, GM-741 R1-R3 and R5 shapes plus reranked r@10 / MRR lower bound >= -1 pt (Recommended)**: what users see is reranked and floored; GM-737 gated the embedder alone; risk: one more measure step (~1 h of Rust CE dumps, cached pairs reused where windows match). / b. no: GM-737's G-A suffices; faster; risk: a rerank or floor interaction ships unmeasured. CW absent is **not** a control here (floors change) |
| D7 | latency threshold | **a. +10% on the rerank-on path, +25 ms off it (Recommended)** / b. +10% everywhere / c. report only; benefit and risk in section 4 |
| D8 | sequencing | **a. land the variant code with `cre` `UNPUBLISHED` (jina stands in), flip the default in the same release once M1 lands (Recommended)**: code, tests and measurements do not wait on the upload; risk: a release may ship with the variant dormant if the upload slips. / b. hold the whole task until the upload: one coherent change; risk: blocks on an owner action with no date |
| D9 | M12 caveat of GM-737 | **a. re-run the pass-time cost in the latency slice's quiet window (Recommended)**: honours the pre-registered "load < 7"; risk: ~1 h of machine time. / b. accept GM-737's numbers (1.07x, worst round 1.27x vs 1.5x gate): no cost; risk: the condition stays unmet on paper |
| D10 | GM-456 risk for a default model (5.2) | **a. ship, with the rollback path of 5.2 ready (Recommended)**: the gain (+0.169 MRR over jina int8) reaches users; risk: a later ban forces a release and a re-embed. / b. ship CRE opt-in only until A4 is settled in writing: no exposure; risk: almost no user gets the gain |

## 11. Code facts relied on (and how they were found)

| fact | source |
|---|---|
| callers of `EmbeddingPipeline::embed_query`: `search_code::handle`, `QueryCtx::resolve_lazily`, `resolve_lazily_off_worker`, 2 integration tests | g-mesh `find_callers embed_query` |
| refs of `EncoderSpec::production`: `load_with_max_sequence_length`, `pipeline::build`, `embed_eval::parity`, 4 tests | g-mesh `find_references EncoderSpec::production` |
| refs of `model::embedding_version`: `pipeline::build`, one backfill test; `EmbeddingPipeline::embedding_version` called by `backfill::run` | g-mesh `find_references` (id-anchored) and `find_callers` |
| `DEFAULT_MODEL_NAME`: 12 refs in 8 files | g-mesh `find_references ... answer=files` |
| `EMBEDDING_DIM`: 19 refs in 11 files (unchanged by this task) | g-mesh `find_references ... answer=files` |
| `check_default_weights`: `pipeline::build`, `loadable_files` | g-mesh `find_references` |
| `similarity::floor` callers: `below_floor`, `by_semantic_neighbours`, `embed_eval::floor_parity`, 2 tests | g-mesh `find_callers` |
| `graph::search::by_vector` caller: `search_code::search`; `hits_by_id` caller: `rows_by_id`; `search_code::search` callers include `find_definition::by_semantic_neighbours` | g-mesh `find_callers` (three calls) |
| `storage::vectors::search` has test callers only (the production scan is `graph::search`) | g-mesh `find_callers` |
| `count_embedded_nodes` caller: `search_code::handle` | g-mesh `find_callers` |
| `cache::fingerprint` caller: `pipeline::identify` | g-mesh `find_callers` |
| `Embedder` implementors: `EmbeddingModel` + 6 test fakes (so the prefix belongs in the pipeline, visible to fakes) | g-mesh `find_implementations` |
| production vector SQL locations | `grep "vec_distance_cosine\|FROM vectors" core/src` (non-code-graph question: SQL strings) |
| ONNX Runtime 1.20.0 under `ort-sys` rc.9 | `grep` of `~/.cargo/registry/.../ort-sys-2.0.0-rc.9/build.rs` |
| floors per arm, floor parity | `python3` over `gm737/measure/report-ga.json` |

No g-mesh call failed or was slow.
