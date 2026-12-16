# GM-762 S9: why CRE's rerank-on latency is higher than jina's

Input: S8 (`docs/results/gm-762-latency.md`): rerank-on p50 cre 480 ms vs jina 397 ms (x1.21, D7 bound x1.10); rerank-off 119 vs 115 ms. Question: where do the extra ~80 ms go?

## Verdict

- **Found cause, about 30 ms of the gap:** CRE's top 30 rows have longer cross-encoder texts. The reranker scores the same **30 pairs** per query in both arms, but CRE's pairs carry **+11% tokens** (3061 vs 2758 per query, +305). Scoring time is close to linear in tokens, so at S8's cost per token (0.102 ms) that adds **about +31 ms**. A fit on the probe gives +30 ms at S8's load.
- **No second cause in any stage.** The probe timed each stage of the rerank path separately. Apart from scoring, CRE is never slower: the window search is 147 vs 159 ms and building the texts is 12.8 vs 11.0 ms (probe p50s, under heavy load).
- From these causes alone, the cre p50 would be about 397 + 4 (embedder) + 2 (texts) + 31 (scoring) = **434 ms, x1.09**. That is just inside the 1.10 bound. The other ~45 ms of S8's 83 ms gap has no cause in the code path. It is the same size as the spread between repeated runs of the same configuration in S8 (jina 366-425 ms, cre 421-516 ms), so it is most likely measurement noise. This is an inference, not a proof.

## Suspects checked

| # | suspect | finding | how |
|---|---|---|---|
| 1 | CRE's lower floors let more candidates into the reranker | **No.** The floors only decide whether the reply shows a weak-match verdict (`below_floor` -> `verdict` / `low_similarity`). Nothing in the rerank path calls them. Pairs per call: 30.0 in both arms. | g-mesh `find_callers(Floors::of)` -> only `mcp::similarity::floor`; `find_callers(similarity::below_floor)` -> `verdict`, `low_similarity`. Probe: `pairs` = 30 in all 364 calls. |
| 2 | `CRE_L6_BETA` 80 vs 40 changes how many rows are reranked | **No.** Beta is used only in `blended_order` (`logit + beta * cosine`), after scoring. The window is the fixed constant `rerank::WINDOW = 30`. | g-mesh `find_callers(Reranker::order)` -> only `search_code::first_page_reranked`; `find_references(rerank::WINDOW)` -> only `search_code.rs` (lines 498-499). |
| 3 | Window size or truncation depends on the embedder | **No.** The window is 30, `MAX_PAIR_TOKENS` is 512, and `ce_text` / `BODY_BUDGET` 48 are the same for both embedders. No pair came near the 512-token cap (max 275 tokens; 0 of 10,920 texts at 500 or more). | Source read: `rerank.rs:256,260`, `ce_text.rs:26`, `window_texts`. Probe `text_tok`. |
| 4 | The arms use different rerank models or thread counts | **No.** All 10 S8 timing arms used the same binary (`GM-761/target/release`) and wrote `outcome: loaded`, `variant: l6`, `dir: .../ms-marco-MiniLM-L6-v2-quint8` (the pinned int8 model), or `off` for the off arms. The thread count is `min(4, physical cores)` in the same binary. | `run-final2/timing/arms.jsonl` `outcome_file` and `bin`. |
| - | (found) the texts of the top 30 differ in length | **Yes.** Median text length 74 vs 64 tokens. CRE has more tokens in 21 of the 30 queries (paired by query: median +313 tokens, scoring +24 ms median under probe load). | Probe. |

## Control

One observation that separates the suspects: per query, the **number of pairs** and the **total pair tokens** going into the scorer, plus the time per stage, for both arms.

- If suspects 1-3 were the cause, the pair count would differ. It does not: 30 = 30.
- If suspect 4 were the cause, the time per token would differ. It does not: 171 (cre) vs 185 (jina) ms per 1,000 pair tokens in the probe. That gap is load noise and goes the other way.
- Token count is what separates the arms: +11%. Scoring time follows tokens: the fit over all 364 calls is 0.174 ms per token + 28 ms fixed, r = 0.73.

## Probe

- Temporary timing code in `first_page_reranked`, in a throwaway worktree at 44793bc3 (since removed; GM-761 itself was never edited). It logged per call: pairs, query and text token counts (the reranker's own tokenizer), distinct files, and times for the window search, `window_texts`, and `Reranker::order` (which includes the reranker's tokenization). Only `g-mesh` was rebuilt (`cargo build --release -p g-mesh`, real 175 s); the plugins came from GM-761's target.
- Driver: S8's `eval/embedding/gm464_latency.py`, unchanged, on APFS clones of S8's `home-jina` and `home-cre`. Same CRE weights, same int8 L6 model, NQ 30, 2 timed passes, arms in the order jina, cre, cre, jina. Each arm made 91 scoring calls (1 first call, 30 warm-up, 60 timed).
- Machine state: load was 244 when the probe was launched. The script waited 1,746 s for the 1-min load to drop below 6 and then measured. Arm uptimes: jina#1 176 -> 25, cre#2 25 -> 8.5, cre#3 8.5 -> 13.8, jina#4 13.8 -> 8.5. Every arm's own gate (load < 6, held for 30 s) was open at its start. **Absolute times are inflated about 1.75x against S8** (jina scoring p50 494 ms vs S8's whole rerank cost of about 282 ms). Use only the token counts and the ratios; the token counts do not depend on load. Driver p50s (752/715/776/647 ms) are not D7 numbers.
- Data: `.data/g-mesh/gm762/s9-probe/` (`run_probe.sh`, `analyze.py`, `summary.txt`, `probe-<arm>-<n>.jsonl`, per-arm `arms.jsonl`).

| arm | calls | pairs/call | pair tokens/call | text chars/call | files/call | search ms p50 | texts ms p50 | score ms p50 |
|---|---|---|---|---|---|---|---|---|
| jina | 182 | 30.0 | 2758 | 7281 | 22.2 | 159.0 | 11.0 | 493.5 |
| cre | 182 | 30.0 | 3061 | 7990 | 22.6 | 146.5 | 12.8 | 531.8 |

Pair tokens are the query, the text and 3 special tokens, capped at 512. Score ms p50 per arm: jina 519 / 465, cre 521 / 550. The spread between repeats of the same arm (up to 54 ms) is larger than the difference between jina and cre.

## Fix options

The bound misses by a small margin and about half of the gap is unexplained, so option 1 comes first.

1. **Re-measure D7 with less noise (no code change).** The causes found predict x1.09, inside the bound. S8 used 3 arms per embedder; this would use 6, each with 5 passes, and keep the load gate across the whole arm, not only at its start. Expected result: the ratio moves toward about 1.09. Quality cost: none (no gate is touched). Risk: 1.09 is close to 1.10, so it may still fail. Edit map: none; `.data/g-mesh/gm762/run_latency.sh` (`ARMS`, `PASSES`) and `gm464_latency.py:gate` (make the gate hold for the whole arm).
2. **Rerank fewer rows for CRE: a window of 27 instead of 30.** This takes 10% fewer pairs, which cancels the +11% tokens. Expected gain: about 30 ms, back to parity with jina. Quality cost: GM-761's R1-R5 and D9 gates (`gm-761-round3g-test.md`) were all measured at a window of 30 with beta 80. They would need to be re-run with a window of 27. The existing rerank caches already cover the top 30, so this is an offline re-run, not a re-scoring. Beta and the floors stay as they are. Edit map: `core/src/embedding/rerank.rs:WINDOW` (line 256) -> a `window` field on the variant spec (`core/src/embedding/variant.rs:EmbedVariantSpec`, line 37, beside `CRE_L6_BETA` at line 148); `core/src/mcp/search_code.rs:first_page_reranked` (lines 498-499 read the window from the loaded embedder); the parity test `rerank.rs` line 1054 (`fixture.k == WINDOW`).
3. **A smaller body budget in the cross-encoder text for CRE** (`BODY_BUDGET` 48 -> about 38 tokens). This cuts up to about 10 tokens per pair, about 300 per query. Expected gain: up to about 30 ms. Quality cost: the highest of the three. It changes the text the reranker reads, so the rerank caches must be rebuilt, and R1-R5, D9 and the beta-80 fit all need re-running. The `ce_text` parity fixture would change too. Edit map: `core/src/embedding/ce_text.rs:BODY_BUDGET` (line 26) and `body` (lines 239-260), which would take the budget as a parameter from the variant; `search_code.rs:window_texts` (lines 532-556); the fixture check at `ce_text.rs` line 333.

## g-mesh calls

`find_callers(Floors::of)`, `find_callers(similarity::below_floor)` (suspect 1); `find_callers(Reranker::order)`, `find_definition(first_page_reranked)`, `find_definition(window_texts)`, `find_references(rerank::WINDOW)` (suspects 2-3, edit map). All answers were complete (no `hasMore`, nothing unresolved). grep was used for single known files (`rerank.rs`, `ce_text.rs`, `variant.rs` outlines).
