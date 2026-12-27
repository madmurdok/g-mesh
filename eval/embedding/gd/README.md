# eval/embedding/gd: the GDScript rerank read (GM-795)

Design: `docs/design/GM-795-gdscript-rerank-read.md`. One question: does the
QAT reranker hold up on GDScript against today's L6 (section 5's rule)?

## Layout

| path | what |
|---|---|
| `corpora.toml` | Pixelorama only (the public corpus) |
| `variants.toml` | symlink to `../variants.toml` |
| `targets/pixelorama.jsonl` (+ `.skips.jsonl`) | seed-795 targets, `addons/` excluded |
| `queries/pixelorama.jsonl` | authored queries, ids `pxo-gNNN`; no mechanical name queries |
| `work/` | local, gitignored |

**The run's eval dir is private**, not this one:
`~/Projects/ClaudeProjects/.data/g-mesh/GM-795/gd/` holds its own
`corpora.toml` with both corpora, lovecraft-td's targets and queries (ids
`ltd-gNNN`), and copies of Pixelorama's files from here. Nothing from
lovecraft-td is committed; the freeze record
(`docs/results/gm-795-gdscript-eval.md`) lists every file's sha256 only.

## Commands (from the repo root; `P` = the private eval dir, `W` = its work dir)

```
python3 eval/embedding/sample_targets.py --corpus pixelorama --language gdscript \
    --index-db $W/pixelorama.sqlite --checkout $W/corpora/pixelorama \
    --seed 795 --count 130 --exclude-path addons/ --out eval/embedding/gd/targets/pixelorama.jsonl
python3 eval/embedding/check_queries.py pixelorama --checkout $W/corpora/pixelorama \
    --eval-dir eval/embedding/gd --seed 795

# Rust scores: once per reranker (l6, qat) per header rule: four dumps. `python` is the rule the
# product ships from 4.45 (GM-799: Python header rule plus the script-class header of a Type) and
# the default; `shipped` is the GDScript rule as shipped before 4.45 (brace rule), context only.
python3 eval/embedding/gm700_rust_pairs.py dump --work $W --eval-dir $P --ce <ce> \
    --header-rule <rule> --out $W/dump-<ce>-<rule>
RERANK_DUMP_IN=$W/dump-<ce>-<rule>/pairs.jsonl RERANK_DUMP_OUT=$W/dump-<ce>-<rule>/logits.jsonl \
    G_MESH_RERANK_MODEL=<ce> G_MESH_RERANK_MODEL_DIR=<the ce's quint8 model dir> \
    cargo test -p g-mesh-embed --lib -- --ignored \
    rerank::tests::dump_logits_for_the_offline_eval
python3 eval/embedding/gm700_rust_pairs.py import --work $W --eval-dir $P --ce <ce> \
    --header-rule <rule> --dir $W/dump-<ce>-<rule> --cache-dir $W/rerank_cache_<ce>

python3 eval/embedding/gm795_gdscript_read.py --work $W --eval-dir $P \
    --l6-cache $W/rerank_cache_l6 --qat-cache $W/rerank_cache_qat \
    --header-rule shipped --header-rule python --decide-on python --out <dir>
```
