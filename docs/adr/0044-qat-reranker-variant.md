# 0044. The rerank model is a selectable variant

## Status
Accepted (GM-741; owner decisions D1-D4, D6 of the design note, all as
recommended). The go rule passed (GM-741/S15), GM-756 published `qat` and
replaced its placeholder pins, and GM-743 made `qat` the default for every
language, GDScript included (owner, 2026-12-28: "QAT для всех языков
(Recommended)", after GM-795 measured `qat` above `l6` on GDScript:
[results](../results/GM-795-gdscript-rerank.md)).
Design note: [`GM-741-qat-reranker.md`](../design/GM-741-qat-reranker.md).
Supersedes in part [ADR 0016](0016-cross-encoder-rerank.md) and
[ADR 0043](0043-int8-rerank-one-pair-per-run.md): which weights rerank, and
the blend weight being one constant.

## Context
GM-734 trained `cross-encoder/ms-marco-MiniLM-L6-v2` further on code search
pairs with quantization-aware training. Its quint8 export has the same graph
inputs, output and tokenizer as today's model and 27 KB fewer bytes, but its
logits sit on a much narrower scale, so the blend `logit + beta * cosine`
fitted at beta 40 for today's model does not carry over. A user who sees a
regression needs a way back that does not need a rebuild or a download.

## Decision
- **Variants.** `core/src/embedding/rerank.rs` pins each variant in one
  table entry (`RerankVariant`, `VariantSpec`): name, directory, repo,
  commit, ONNX path, both files' sizes and sha256, and the blend beta.
  `qat` is the QAT-trained model from g-mesh's own Hugging Face repo; `l6`
  is today's model at beta 40, unchanged.
- **Selection.** `G_MESH_RERANK_MODEL`, else `[rerank] model` in the global
  config, else the default `qat` (`RerankVariant::DEFAULT`), for every
  language. A value naming no variant logs one line and gives the default.
  With no variant set, `G_MESH_RERANK_MODEL_DIR` is the default `qat`'s
  directory: a directory holding `l6`'s files needs `l6` selected.
- **Directories.** Each variant has its own directory under
  `~/.g-mesh/models/` (`g-mesh-reranker-l6-qat`, `ms-marco-MiniLM-L6-v2`), so
  `model fetch` of one never overwrites the other and rollback to `l6` needs
  no download. `G_MESH_RERANK_MODEL_DIR` overrides the selected variant's
  directory. A flat mirror serves `<base>/<directory>/model.onnx`.
- **Fallback.** When a published default `qat` is selected by no setting, its
  directory is not overridden and lacks a file, and `l6`'s directory holds
  both files at their pinned sizes, the daemon loads `l6`, logs it once, and
  `g-mesh status` says so. An explicit choice never falls back.
- **Blend weight.** Each variant carries its own beta, fitted on eval v2 FIT
  against its own logits. The similarity floors and the verdict read the
  embedding cosine only and do not change. `G_MESH_RERANK_BETA` overrides the
  beta of the selected variant only while that variant itself is loaded; a
  fallback or a stand-in always ranks at its own beta.
- **Unpublished pins.** Until the upload, `qat`'s repo and commit are
  `UNPUBLISHED` placeholders and `model fetch` refuses to download it; its
  beta is NaN (not fitted), and the daemon refuses to rerank with it
  unless `G_MESH_RERANK_BETA` is set.
- **Unpublished variant stands in (deviates from D3).** While `qat` is
  unpublished (`RerankVariant::published`), selecting it, explicitly or as
  the default, loads its fallback `l6` instead: from `l6`'s own default
  directory, at `l6`'s own beta, with one daemon log line and a
  `g-mesh status` / `model` note that `qat` is not published yet.
  `model fetch` then fetches `l6`. `G_MESH_RERANK_MODEL_DIR` applies only to
  the variant selected and loaded (it may hold `qat`'s only copy), so the
  stand-in never reads, fetches into or advises about it, and `model fetch`
  refuses a directory holding another variant's `model.onnx`. `qat` itself loads only with both
  `G_MESH_RERANK_MODEL_DIR` and `G_MESH_RERANK_BETA` set, for measurement.
  Publishing is the pin change plus flipping `RerankVariant::DEFAULT`; the
  stand-in rule then goes dormant.

## Withdrawing the published `qat` artifact
`qat` is pinned to `madmurdok/g-mesh-reranker-l6-qat` at commit
`571bcbacd27c2999bb7b06bb765c6cd8a17bd8bc`; its blend beta over jina cosines
is 5.0 (fitted in GM-741). If that artifact must be withdrawn:

- **User side, no rebuild or download.** `G_MESH_RERANK_MODEL=l6` or
  `[rerank] model = "l6"`, then restart the daemon (`g-mesh stop`). This is
  also the way back to `l6` for a user who prefers it to the default. `l6` is already in
  `~/.g-mesh/models/ms-marco-MiniLM-L6-v2` for anyone who fetched it, at its
  own beta.
- **Release side.** Set `RerankVariant::DEFAULT` back to `L6`; in any case put
  `QAT`'s `repo` and `revision` back to `UNPUBLISHED` placeholders (a repo
  starting with `UNPUBLISHED`). The stand-in rule then returns: selecting
  `qat` loads `l6`, `model fetch` refuses to download `qat`, and
  `g-mesh status` says `qat` is not published.

## Consequences
- Two pinned models to maintain until `l6` is retired by a later task.
- A user upgrading with only `l6` fetched keeps ranking with `l6` (the
  fallback above) until `g-mesh model fetch` adds `qat`.
- The learned prose verdict ([ADR 0048](0048-learned-prose-verdict.md)) was
  fitted on the `l6` stack; it is re-fitted on the default `qat` stack in
  GM-802 and keeps its `l6` model for users still ranking with `l6`.
- The eval scripts take `--ce l6|qat` (`rerank_eval.SHIPPED_CE`); their
  default stays `l6`, unlike the product's, and reproduces their earlier
  outputs.
