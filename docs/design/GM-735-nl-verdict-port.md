# GM-735: ship the learned no-match verdict for natural-language queries (design)

Slice GM-735/S1, design only. Branch `feat/GM-735-nl-no-match-verdict-port`
(off `release-4.41.0`). No production code, tests or measurement runs in this
slice. Line numbers are 1-based, from the branch base `d9c9741c`.

Sources: `docs/design/GM-461-learned-no-match-verdict.md`,
`docs/results/gm-461-learned-no-match-verdict.md`,
`eval/embedding/gm461_learned_verdict.py`, ADR 0045
(`docs/adr/0045-embedding-model-variant.md`), `docs/results/gm-759-ship-cre.md`.

## Task

Owner decision 2026-11-20, verbatim: "Текст: задача на внедрение, имена:
оставить F4 (Recommended)". A prose (natural-language, NL) query gets the
GM-461 L-m verdict (logistic regression over the reranked window); a name
query keeps F4 (cosine of the embedding-order top row against its language's
floor). Acceptance criteria (from the task):

1. The Rust verdict matches the Python model on all v2 rows (parity test with a control).
2. NL confident-wrong (CW) drops vs F4 on an eval not used to choose any shipping parameter.
3. The TypeScript/Rust misled rise is addressed or accepted by the owner.
4. Name queries still use F4.

Terms used below. *Misled*: a right top row (the expected symbol shown first)
that gets the warning; the share of right tops that do. *CW*: a wrong or absent
top row shown without a warning. *Kept*: right tops shown without a warning.
*Soft verdict*: for a prose query the product never says "no match"; it adds
the `lowSimilarity` sentence ("the top row may still be right, check it").
This task changes **when** that sentence is added for prose queries; it does
not change the sentence, the wire shape, or the name-query `noMatch` verdict.

## Blocking findings

**B1. The GM-461 model was fitted at beta 40; production ranks at beta 20.**
GM-461 ran `gm461_learned_verdict.py` with its default `S.BETA = 40`
(`gm699_separability.py:27`). ADR 0045 moved the shipped jina `l6` blend
weight 40 -> 20 (`core-embed/src/rerank.rs:120`, `betas: Betas { jina: 20.0, .. }`).
The blend decides which row is shown first (index `t`), and five of the nine
features are read at `t` (`cos_t`, `logit_t`, `gap_logit`, `has_doc`, the
language one-hots), as is the label. So the published coefficients,
threshold and every GM-461 number (dCW -16.39 pts, the TS/Rust misled rise)
describe a stack that no longer ships. **The model must be refitted on FIT at
beta 20 before anything is ported**, and the headline must be re-measured.
No new scoring is needed: the Rust CE cache `rerank_cache_gm700_rust` holds
logits for every K=30 pair, independent of beta (ADR 0045: "logits and rows
unchanged, only the stored orders move"); the script already takes `--beta 20`.

**B2. The CE logits are computed in the search path and then thrown away.**
`Reranker::order` (`core-embed/src/rerank.rs:936-968`) scores the window and
returns only the order (`Option<Vec<usize>>`). `logit_t` and `gap_logit` need
the logits; `Reranker` must return them (edit map below). Not a missing
feature, but the port cannot be done in `similarity.rs` alone.

**B3. Which model was loaded is not visible to the caller.**
`Outcome::Loaded { scorer, beta }` (`rerank.rs:673-678`) records the beta but
not the rerank variant (`l6` or `qat`), and `beta` may come from
`$G_MESH_RERANK_BETA` (`RerankSettings::beta_override`, `rerank.rs:540`). The
model is valid only for (embedding `jina`, rerank `l6`, beta 20.0, K 30).
`Reranker` must expose the loaded variant and whether the beta is the pinned
one, so every other combination falls back to F4.

Every feature is otherwise available at the point the verdict is judged
(table in section 2). No feature is missing.

## 1. Where F4 and the NL/name decision live today

`search_code::handle` (`core/src/mcp/search_code.rs:317-410`) ranks the page,
then judges it:

- **Name verdict (F4, hard `noMatch`):** `similarity::verdict`
  (`core/src/mcp/similarity.rs:387-407`) -> `below_floor` (`353-365`): first
  page, rows present, and every row on the *embedding-order* page is below
  `floor(variant, row.language)` (`298-304`; tables `JINA_FLOORS` `286-287`,
  `CRE_FLOORS` in `core-embed/src/variant.rs:143`), and the query is not prose.
- **Prose verdict (F4, soft sentence):** `similarity::low_similarity`
  (`416-425`): the same `below_floor` and `is_prose_query(query)`.
- **NL vs name decision:** `similarity::is_prose_query` (`342-344`): whitespace
  inside the trimmed query. It is the same rule as the eval's
  `shipped_floor_rates.rust_is_prose`, which GM-461 used to split NL from NAME
  (and asserted on every v2 query).
- **The rows judged:** `Ranked.judged` (`search_code.rs:416-427`) is the
  embedding-order page even when the shown page is reranked
  (`first_page_reranked`, `488-527`), so today's verdict never depends on the
  rerank. F4's "every row below its own floor" equals GM-461's F4 ("cosine of
  the embedding-order top-1 against the floor of its language") on a
  one-language page.
- **The rerank:** `first_page_reranked` reranks only a first, complete page,
  when the scorer is loaded, the window has at least 2 rows, and
  `rerank::confident` (exact-name skip, `rerank.rs:384-387`) does not fire;
  any failure keeps the plain page. Window `rerank::WINDOW = 30`
  (`rerank.rs:256`), order `blended_order` (`rerank.rs:361-381`, ties in
  window position, exactly the eval's `lexsort`).

### g-mesh answers

g-mesh was queried through the server's index of the main checkout (no
`select_project` tool was exposed in this session; the main checkout is on
`release-4.41.0`, the same tree as this branch, which changes no code).

| question | call | answer |
|---|---|---|
| where the verdict code is | `search_code("no-match verdict from cosine similarity floor per language")` | `similarity::low_similarity`, `floor`, `NoMatchReason::BelowSimilarityFloor`, `search_code::SearchPage.no_match` |
| who calls `low_similarity` | `find_callers(mcp::similarity::low_similarity)` | `search_code::handle` only. **Incomplete:** it missed the test callers; `grep` in the two known files finds 3 in `search_code.rs` tests (916, 1003, 1014) and 8 in `similarity.rs` tests (462-827) |
| who calls `verdict` | `find_callers(mcp::similarity::verdict)` | `similarity::partial_verdict`, `search_code::handle`, test `a_page_below_the_floor_says_no_and_a_page_above_it_says_nothing` |
| who uses `is_prose_query` | `find_references(mcp::similarity::is_prose_query)` | `refuses_row`, `is_specifier_page`, `verdict`, `low_similarity` (all in `similarity.rs`) |
| `handle` body | `find_definition(mcp::search_code::handle)` | `search_code.rs:317-410`; verdict computed on `judged` at 379-387 |
| the rerank's order function | `find_references(order)` -> ambiguous -> `find_definition(id rerank::Reranker::order)` | `core-embed/src/rerank.rs:936-968`, returns order only |
| who calls `Reranker::order` | `find_callers(id rerank::Reranker::order)` | no resolved edges; `untypedReceiverCalls`: `search_code.rs` (1, line 506) and `core-embed/src/rerank/variant_tests.rs` (2, lines 60, 263), confirmed by grep in those files |
| Rust twin of the eval's `structured_doc` | `search_code("structured doc comment: drop sections ...")` | `text::structured_doc`, `core-embed/src/text.rs:318` |

## 2. How the model ships, and feature availability

### Constants

One Python script, `eval/embedding/gm735_nl_verdict_export.py` (new), reuses
`gm461_learned_verdict.py`'s `features`, `Model`, `cv_lambda`,
`matched_threshold` (imported, not copied), and:

1. runs `G.setup` with `--ce l6`, beta read from `R.SHIPPED_CE['l6']['betas']['jina']`
   (20; the script stops if it is not 20.0, so a later beta change forces a refit);
2. fits the NL model on **FIT only** (lambda by the same 5-fold CV, seed 461),
   checks the GM-461 stop rules (sign/net-cosine rule; a stop ends the slice);
3. computes the threshold on FIT (rule chosen by owner question Q2) and moves
   it off any FIT row (see "Threshold tie" below);
4. writes two files from the same in-memory fit:
   - `core/src/mcp/nl_verdict_model.rs` (generated, `// @generated by
     eval/embedding/gm735_nl_verdict_export.py; do not edit`): `COLUMNS`
     (feature names in order), `MEAN: [f64; 9]`, `SD: [f64; 9]`,
     `WEIGHTS: [f64; 9]`, `INTERCEPT: f64`, `THRESHOLD` (one value, or one
     per language under Q2 option A), and the stack the fit is valid for:
     embedding `jina`, rerank `l6`, beta `20.0`, window 30, CE onnx sha256.
     Numbers are written with `repr` (shortest round-trip), so Rust parses the
     exact f64.
   - the parity fixture (section 3), whose `model` block repeats the same
     constants.
5. `--check` regenerates both in memory and diffs them against the committed
   files (exit 1 on any difference), as `v2/build.py --check` does.

Mean/SD and weights ship separately (not folded into raw-scale weights) so
the Rust code is the Python formula line by line: `z = INTERCEPT + sum((x -
MEAN) / SD * WEIGHTS)`; refuse (add the sentence) when `z < THRESHOLD`.

Regeneration: re-run the script when any input moves (beta, CE weights,
embedding model, floors used for the F4 kept target, eval v2 rows). The
parity test asserts the generated constants equal the fixture's `model`
block, so regenerating one file and not the other fails CI.

**Threshold tie.** `matched_threshold` returns the z of a FIT right row
itself (`s[kept_target - 1]`), so at least one v2 row sits exactly on the
threshold, and a last-bit difference between numpy's dot product and Rust's
sum would flip it. The export ships `t' = (z_k + z_next) / 2`, the midpoint
between that z and the next lower distinct FIT z; this changes no FIT verdict
(and so no FIT kept count). The script asserts that the smallest `|z - t'|`
over all v2 rows is above 1e-6 and prints it.

### Features at the verdict point

All are read inside `first_page_reranked` after the rerank, on the window
`window.results[..reranked]` (K = min(30, rows)):

| feature | Python (`features`, `gm461_learned_verdict.py:92-133`) | Rust source | available |
|---|---|---|---|
| `cos1` | cosine of the embedding-order row 0 | `window.results[0].score` (`SearchResult.score`, cosine to the int8 stored vector) | yes |
| `cos_t` | cosine of the shown row | `window.results[order[0]].score` | yes |
| `logit_t` | CE logit of the shown row | `logits[order[0]]` | **after B2** |
| `gap_cos` | row 0 minus row 1 cosine | `results[0].score - results[1].score` | yes |
| `gap_logit` | logit of shown top-1 minus shown top-2 | `logits[order[0]] - logits[order[1]]` | **after B2** |
| `has_doc` | `structured_doc(docComment).strip()` non-empty, for the shown row | `search::node_text_columns` already read in `window_texts` (`doc_comment`) -> `!text::structured_doc(doc).trim().is_empty()` | yes (needs the columns kept, or a flag per row returned from `window_texts`) |
| language one-hots (python, rust, typescript; go = all zero) | `node_lang` of the shown row | `window.results[order[0]].language` | yes |

When the learned verdict does **not** apply, the prose page keeps F4
(today's `low_similarity`), with no change:

- the query is a name (`!is_prose_query`): F4 always (criterion 4);
- no rerank ran: rerank off/absent/failed, cursor page, partial (embedding
  pass owed), window < 2 rows, `confident` fired, scoring failed;
- the loaded stack is not the fitted one: embedding `cre`, rerank `qat`, or a
  `$G_MESH_RERANK_BETA` override (B3);
- the shown row's language has no one-hot (a language outside go, python,
  rust, typescript): F4, as `Floors.default` does for floors.

On the eval none of the first group occurs for NL rows (GM-699: `confident`
fires on 0 of 1,652 NL queries); the export script asserts that, and counts
v2 NL rows with a window under 2 (expected 0), so Python's and Rust's
fallback sets agree.

## 3. Parity test

**Fixture** `core/src/mcp/testdata/nl_verdict_parity.json`, written by the
export script, no labels (nothing in it says which row is right, so the
fixture leaks no outcome):

- `model`: the constants block (as above) and the stack keys.
- `nl`: every v2 NL row with a window (1,652 expected): `corpus`, `id`,
  `query`, and the window as parallel arrays `cos[k]`, `logit[k]`,
  `hasDoc[k]`, `lang[k]` (k <= 30), plus Python's `order` at beta 20, the 9
  features, `z`, and `refuse` (bool). Rough size 2-3 MB; acceptable next to
  `rerank_parity.json` (0.9 MB). Logits are stored as written by the Rust
  cache; the script asserts each round-trips through float32, so Rust reads
  them as `f32` exactly as `Scorer::score` returns them.
- `name`: every v2 name row (1,779): `query`, `cos1`, `lang0`, and F4's
  verdict at the shipped floors.

**Rust test** (`core/src/mcp/nl_verdict_tests.rs`, new), lib test, no model
needed:

1. For every `nl` row: compute the order with `rerank::blended_order(logits,
   cos, 20.0)` and assert it equals `order`; build the features from the
   window with the production function; assert each feature within 1e-12 and
   `z` within 1e-9 of Python's; assert `refuse` equal on **every** row.
2. For every `name` row: the production entry point with the row's query
   (and a window) returns F4's verdict, never the model's.
3. The generated constants equal the fixture's `model` block bit for bit.

**Tolerance.** Both sides compute in f64; the only difference is summation
order (~1e-15). 1e-9 on z, exact on the verdict, made meaningful by the
threshold-tie rule (no row within 1e-6 of `t'`).

**Controls** (the tests slice picks 6-8; the export script refuses to write
the fixture unless each feature control below flips at least one `nl`
verdict, the way `gm464_rerank_fixture.py` refuses an order that F4 already
gives):

| control (revert in code) | test that must fail |
|---|---|
| skip standardisation (`x * w`, no mean/SD) | NL parity |
| `cos_t` read at row 0 instead of the shown row | NL parity |
| `gap_logit` in embedding order (`logit[0] - logit[1]`) | NL parity |
| `has_doc` / language read at row 0 instead of the shown row | NL parity |
| `z <= t` instead of `z < t` with the unmidpointed `t` | NL parity (only if the export keeps a tie row as a deliberate canary; else drop) |
| route name queries through the model | name routing |
| ignore the stack gate (qat or a beta override still uses the model) | gate unit test (section 5) |
| `has_doc` from the raw doc comment instead of `structured_doc` | `has_doc` unit test on a doc that is all dropped sections |

## 4. Fresh eval for criteria 2 and 3

### What is already used

- **v2 FIT (807 NL):** fits everything (coefficients, lambda, threshold,
  beta 20 per ADR 0045).
- **v2 held-out (845 NL):** chose no shipping parameter, but it has been
  read many times: GM-461 (S2 diagnostic plus the measure run, beta 40),
  GM-452/S12, GM-741 and GM-759 (beta 20, F4 and the GM-461 arms). The
  TS/Rust misled rise itself was found on it. It qualifies for criterion 2 by
  the letter (no parameter chosen on it); it does **not** qualify for a
  TS/Rust decision made after looking at it.
- **The `confirm` set** (`eval/embedding/confirm/queries`, GM-422) is already
  inside v2 (v2 = GM-398 + confirm + GM-460 stage 2), so it is not fresh.

There is no unused NL query set on disk.

### Size the TS/Rust question needs

At beta 40 the held-out had 83 TypeScript and 47 Rust right tops; the
misled rise was +10.8 pts (TS) and +6.4 pts (Rust). L-m moved the verdict on
about a quarter of right tops (64 of 247). A paired test that detects a
+10 pt misled rise at 80% power with that discordance needs about 190 right
tops **per language**: about 420 TypeScript positives (46% of TS positives
are right tops) and about 660 Rust positives (29%). For comparison, GM-460
stage 2 authored 338 queries with six blind agents. With today's held-out
counts the 95% interval on a per-language misled delta is about +-12 pts
(TS) and +-15 pts (Rust): it can show a large rise, not rule out a
moderate one.

### Options (owner question Q1)

- **A. Pre-register on FIT, confirm once on v2 held-out at beta 20.** Every
  choice (threshold rule, any per-language handling) is fixed on FIT and
  written into this note before held-out is read; the measure slice reads
  held-out once and applies a fixed rule. Cost: no authoring, ~1 measure
  slice. Risk: held-out is not "unseen" (the problem was found on it), and
  per-language misled intervals stay wide (see above).
- **B. Author a fresh NL slice (v3) on the same six corpora**, GM-460's
  process (targets sampled with a new seed, disjoint from v1/v2 targets,
  one fresh blind agent per corpus, frozen and verified before any arm
  runs). Sized for the TS/Rust question: ~420 TS + ~660 Rust positives
  plus ~20% absent; Go/Python optional (~100 each) for the pooled CW
  claim. Cost: about 1,300-1,500 queries, three to four times GM-460 stage
  2, plus a v3 run and CE scoring of its pairs. Risk: weeks of authoring; a
  smaller v3 (~300 per language) is cheaper but answers only "no large
  rise".
- **C. Fresh corpora** (one new TS and one new Rust repository) with
  authored queries. Also tests repositories the model never saw, which is
  closer to a user's project. Cost: B plus corpus setup and pinning; the
  same size problem.

Recommendation: **A** for the ship decision, because B's cost is large and
the CW gain is the main claim; B as a follow-up only if the owner wants the
per-language question answered with power.

### TS/Rust handling (owner question Q2), all fixed on FIT

- **A. Per-language thresholds (Recommended).** One threshold per language,
  each matched to F4's kept count in that language on FIT (the GM-461
  matched rule applied per language). By construction the model keeps as
  many right tops as F4 in every language on FIT, so misled cannot rise in
  expectation in any language; the CW gain in TS/Rust is smaller than with
  one global threshold. Four constants instead of one; FIT has 140-175 NL
  positives per language, so each threshold rests on ~50-80 right tops.
- **B. One global threshold, accept the rise.** GM-461 as published:
  largest pooled CW gain, overall misled drops, TS/Rust misled rises (by
  +6 to +11 pts at beta 40).
- **C. Learned verdict for Go and Python only**, F4 for TS and Rust. Smallest
  risk in TS/Rust, gives up the TS/Rust CW gain (at beta 40 TS CW pos 35.4%
  -> 23.2%, Rust 59.0% -> 16.8%).

### Decision rule (fixed before the measure slice reads held-out)

On the confirmation set (held-out under Q1-A), paired bootstrap vs F4, 10,000
resamples, seed 735:

- **Criterion 2 passes** when pooled NL dCW (CW pos + CW absent, as GM-461
  Q4) has a one-sided 95% upper bound below 0.
- **Criterion 3**, per language (TS and Rust reported, Go and Python too):
  passes when the misled delta point estimate is <= +3 pts (the GM-697 name
  budget, reused as a margin); its 95% interval is reported. A language that
  fails is **not** switched to F4 by the measure slice: the result goes to
  the owner, because choosing a fallback on this set would use it to choose a
  shipping parameter (owner question Q3).

## 5. Edit map

### Change

| file | lines | change |
|---|---|---|
| `core-embed/src/rerank.rs` | `Outcome` 673-678, resolution ~840-890 (`Loaded` at 878) | `Loaded` also records the `RerankVariant` loaded and whether `beta` came from an override |
| `core-embed/src/rerank.rs` | `Reranker::order` 936-968 | new `Reranker::scored(..) -> Option<Scored { order, logits }>`; `order` becomes a wrapper (callers: `search_code.rs:506`, `variant_tests.rs:60,263`) |
| `core-embed/src/rerank.rs` | near `scorer` 809-814 | `Reranker::fitted_stack(&self) -> Option<(RerankVariant, f64, bool)>` (variant, beta, overridden) for the gate |
| `core/src/mcp/search_code.rs` | `Ranked` 416-427 | add `nl: Option<NlWindow>` (cosines, logits, order, has_doc, languages of the window) |
| `core/src/mcp/search_code.rs` | `first_page_reranked` 488-527 | call `scored`, keep the logits, collect `has_doc` per window row (from `window_texts`' columns, 533-558, which then returns the flags too), fill `Ranked.nl` when the stack gate passes |
| `core/src/mcp/search_code.rs` | `handle` 379-387 | prose page: learned verdict when `ranked.nl` is `Some`, else `low_similarity` (F4) as today; name page untouched |
| `core/src/mcp/similarity.rs` | after `low_similarity` 416-425 | new `prose_low_similarity(variant, shapes, query, cursor, judged, nl: Option<&NlWindow>)`; `low_similarity` itself unchanged so its 11 test callers stay; module doc gains a short "prose queries" paragraph linking the new ADR |

### New

- `core/src/mcp/nl_verdict.rs`: `NlWindow`, `features(&NlWindow) -> Option<[f64; 9]>`
  (`None` for an unmeasured language or a window < 2), `z(&[f64; 9]) -> f64`,
  `refuses(&NlWindow) -> bool`.
- `core/src/mcp/nl_verdict_model.rs`: generated constants.
- `core/src/mcp/nl_verdict_tests.rs`: parity, name routing, constants, gate,
  `has_doc` tests.
- `core/src/mcp/testdata/nl_verdict_parity.json`: fixture.
- `eval/embedding/gm735_nl_verdict_export.py`: fit at beta 20, export, `--check`.
- `eval/embedding/gm735_nl_verdict_measure.py` (or a flag on the GM-461
  script): arms F4 vs shipped model on the confirmation set, the rule of
  section 4.
- `docs/adr/00NN-learned-prose-verdict.md`: why a learned verdict for prose
  and floors for names, why the stack gate, why per-language thresholds (if
  chosen).
- `scripts/test-select.sh` rule if `eval/embedding/gm735_*` or the fixture
  path has no rule today (else any such change selects `full`).

### Read for context

`similarity.rs` module doc (1-30) and `below_floor`/`verdict` (353-407);
`search_code.rs` `handle` (317-410); `rerank.rs` `blended_order` (361-381),
`confident` (384-387), `RerankSettings` (527-547); `core-embed/src/text.rs`
`structured_doc` (318); `core/src/mcp/search_code_rerank_tests.rs` (how
`rerank_parity.json` is read, 578-710); `gm461_learned_verdict.py`
`features` (92-133), `Model` (200-213), `matched_threshold` (242-249), `main`
(665-).

## Slices after this one

| slice | model | exit criterion |
|---|---|---|
| S2 export (Python) | sonnet | `gm735_nl_verdict_export.py` exits 0 at beta 20 on FIT only (no held-out outcome computed), stop rules pass, `--check` clean; constants and fixture committed; FIT lambda, coefficients, threshold(s) and min `|z - t'|` in the slice result |
| S3 code (Rust) | opus | edit map done; `cargo build`, `clippy -D warnings`, fmt clean; the touched unit tests pass |
| S4 review | opus | no open correctness finding on the diff (gate, fallbacks, feature indices) |
| S5 tests | opus | parity, name routing, constants, gate and `has_doc` tests pass; 6-8 controls listed with their expected failing test |
| S6 verify | opus | `scripts/test-local.sh --base release-4.41.0` green; every control fails in a throwaway worktree |
| S7 measure | sonnet | one read of the confirmation set (Q1); results doc `docs/results/gm-735-nl-verdict-port.md` with pooled dCW, per-language misled, and the section-4 verdict; machine state recorded |

S2 and S3 can run in parallel (S3 needs only the constants' shape; S5 needs
S2's files). If Q1 is B or C, the authoring slices run before S7 and S7 is
the first read of the new set.

## 6. Questions for the owner

**Q1. Which data proves the gain?** The rule says the "text verdict is
better than F4" claim must be shown on queries that were not used to tune it.
No such queries exist yet. Options:
(A, Recommended) reuse the v2 held-out half, with every setting fixed in
advance on the other half: no new work, but these queries have been looked at
several times and the per-language numbers stay imprecise (+-12-15 pts);
(B) write a new query set of ~1,300-1,500 queries on the same repositories:
a clean, powered answer for TypeScript and Rust, at three to four times the
work of the last query-writing round;
(C) as B on two new repositories: also shows the model works on unseen
projects, the most work.

**Q2. What to do about TypeScript and Rust**, where the published model
warns on more correct top results than today (TS 18% -> 29%, Rust 19% ->
26%, numbers from the old setting and to be re-measured):
(A, Recommended) a separate cut-off per language, set so each language
keeps as many correct tops unwarned as today: no language gets worse on the
tuning data, smaller gain in TS/Rust;
(B) one cut-off, accept the rise because the overall rate falls and wrong
answers get flagged much more often;
(C) learned verdict only for Go and Python: no risk in TS/Rust, no gain there.

**Q3. If a language still fails the check on the confirmation data**, what
then? (A, Recommended) stop and bring it to you; the code stays unmerged
until you decide: no hidden tuning on the confirmation data, one more round
trip; (B) switch that language to today's verdict automatically and ship the
rest: faster, but it tunes on the confirmation data and its numbers then
look slightly better than they are.

**Q4. The model only fits today's default setup** (jina embeddings, the
`l6` reranker at its built-in weight). Any other setup (the `cre` or `qat`
models, a custom weight) keeps today's verdict. (A, Recommended) accept:
nothing changes for those users, and the default users get the gain; (B)
also fit a model for `cre`/`qat`: more coverage, but neither is the default
or published, and each needs its own fit and check.

## Owner decisions (2026-12-21)

- Q1: "Вторая половина v2 (Recommended)" - option A: everything fixed on FIT, the measure slice reads v2 held-out once at beta 20.
- Q2: "Порог на каждый язык (Recommended)" - option A: one threshold per language, each matched to F4's kept count in that language on FIT.
- Q3: "Остановиться и спросить (Recommended)" - a language that fails criterion 3 goes to the owner; no automatic fallback.
- Q4: "Оставить им F4 (Recommended)" - only (jina, l6, pinned beta 20, K 30) uses the learned verdict; every other stack keeps F4.

## Owner decision after the held-out read (2026-12-22)

The measure slice (docs/results/gm-735-nl-verdict-port.md) passed criterion 2
and criterion 3 for Go, Python and Rust; TypeScript failed criterion 3
(misled +24.3 pts, CI [+13.5, +36.5]). Owner, per Q3: "Новые TS-запросы до
решения" - ship the learned verdict for Go, Python and Rust now; TypeScript
keeps F4 until a fresh TypeScript query set (a separate backlog task) decides
it. The fitted model and its constants stay unchanged (TypeScript keeps its
threshold in the generated file, so the parity test still covers it); the
shipped verdict excludes TypeScript before the model is asked.
