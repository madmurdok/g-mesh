# 0045. The embedding model is a selectable variant, with its own floors and blend weights

## Status
Proposed (GM-759). Becomes Accepted once `cre` is published and its Hugging
Face commit replaces the placeholder pin. Design note:
[`GM-759-ship-cre.md`](../design/GM-759-ship-cre.md). Supersedes in part
[ADR 0011](0011-embedding-model-int8.md) (which weights embed) and
[ADR 0012](0012-embedded-text-structured.md) (the floor table is per
variant). Builds on [ADR 0044](0044-qat-reranker-variant.md).

## Context
The CodeRankEmbed fine-tune (`cre`) embeds code search better than
jina-v2-base-code, but it pools by CLS, takes a query prefix, and its cosines
sit on a different scale. The similarity floors and the rerank blend
`logit + beta * cosine` were fitted on jina's cosines and do not carry over.

## Decision
- **Per-variant embed models.** `core/src/embedding/variant.rs` pins each
  variant in one table entry (`EmbedVariant`, `EmbedVariantSpec`): name,
  files, sizes and sha256, pooling, query prefix, text-form tag, similarity
  floors. `G_MESH_EMBED_MODEL`, else `[embedding] model`, else `jina` while
  `cre` is unpublished. An unpublished `cre` stands in with `jina` unless
  `G_MESH_MODEL_DIR` names its directory. Rows carry the variant's
  embedding version, so a vector of the other variant is never ranked and is
  a backfill candidate.
- **Rerank beta per (embed, rerank) pair.** The blend weight is a field of
  each rerank variant per embed variant (`RerankVariant::beta(embed)`), and
  the floors and the verdict read the loaded embed variant.
- **Beta fit method.** Cross-encoder logits are scored by the Rust
  `CrossEncoder` the daemon runs (quint8 `l6`, `qat`) over the K=30 windows
  of the embedding run, and cached (`gm700_rust_pairs.py dump` / `import`).
  `gm462_ce_enriched.py --fit-only --arms ship` then sweeps the grid
  (0, 1, 2.5, 5, 10, 20, 40, 80, 160, 320) on eval v2 FIT natural-language
  queries and picks the beta by FIT NL r@10, then MRR, then the smaller
  beta. The pick must be interior to the grid.

  | embed, rerank | beta | FIT r@10 | FIT MRR |
  |---|---|---|---|
  | cre, `l6` | 40 | 0.809 | 0.573 |
  | cre, `qat` | 10 | 0.827 | 0.624 |
  | jina, `l6` | 20 | 0.672 | 0.451 |
- **Jina `l6` beta 40 -> 20.** The 40 was fitted on the Python fp32
  cross-encoder. Re-fitted on the Rust-scored quint8 logits production runs,
  the rule picks 20 (r@10 0.672 against 0.668 at 40; MRR is 0.451 against
  0.455, so the pick follows the r@10 key). Production uses 20;
  `rerank_parity.json` is regenerated at beta 20 with
  `gm464_rerank_fixture.py --beta 20` (logits and rows unchanged, only the
  stored orders move). Results under `docs/results` that name beta 40 are
  history and stay as written.
- **CRE floors (GM-697 method).** `gm697_floor_refit.py` fits the name-query
  floor of each language on the CRE run's structured text: the mechanical
  fit half of the queries, the 3% quantile of the matching name cosines. The
  rust floor stays at the fitted 0.44 by owner decision. Go 0.38, python
  0.50, typescript 0.48; `default` is the lowest of the four.

## Consequences
- Two pinned embedding models to maintain until `jina` is retired.
- A user on `jina` sees one change: the rerank blend weight 20 instead of 40.
- Switching the model re-embeds the project in the background; search keeps
  using the vectors of the loaded variant meanwhile.
- The eval scripts take the embedding run and `--ce l6|qat`; the
  `rerank_eval.SHIPPED_CE` beta stays the Python reference's.
