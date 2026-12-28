# GM-802: refit the learned NL no-match verdict on the qat stack (design)

Slice GM-802/S1, design only. Branch `feat/GM-802-verdict-refit-qat`, on top of
GM-743's `c90662a3` (qat the default reranker). Owner decision (GM-743):
"Переобучить фильтр под QAT в 4.45.0 (Recommended)".

Sources: `docs/design/GM-735-nl-verdict-port.md` (sections 2-4),
`docs/results/gm-735-nl-verdict-port.md`, ADR 0048, ADR 0044,
`docs/results/gm-741-qat-reranker.md`, `core-mcp/src/nl_verdict*.rs`,
`eval/embedding/gm735_nl_verdict_{export,measure}.py`.

## Problem

The verdict (ADR 0048) was fitted on jina + `l6` at beta 20, K 30. Five of its
nine features and its label are read at the row the blend shows first, so on
`qat` at beta 5 it is a different model. `stack_fits` closes the gate on any
other stack, so with qat the default every prose page falls back to F4 and the
GM-735 gain is lost (held-out pooled dCW -16.97 pts, go misled -22.4 pts).

## 1. Inputs of the GM-735 fit, and what changes

| input | GM-735 (l6) | GM-802 (qat) |
|---|---|---|
| eval rows, FIT/held-out split | `eval/embedding/v2/queries` (3,431 queries: 1,652 NL, 807 FIT / 845 held-out; 1,779 name), `ho` flag from v2 | **reused unchanged** |
| embedding order, cosines (`cos1`, `cos_t`, `gap_cos` inputs) | `v2/work/runs/<B.ST>` (jina int8 K=30 lists) | **reused unchanged** (embedding-only) |
| CE texts (`has_doc`, ship texts) | `gm463.build_model_texts(..., "ship")`, python header rule | **reused unchanged** (same text builder; qat tokenizes the same texts) |
| floors behind the F4 kept targets | `shipped_floor_rates.structured_floors()` | **reused unchanged** (cosine-only) |
| CE logits (`logit_t`, `gap_logit`) | Rust-scored cache `v2/work/rerank_cache_gm700_rust` (`ce-minilm-quint8-rust`) | **swap** to `v2/work/rerank_cache_gm741_qat` (`ce-l6-qat-quint8-rust`, Rust dump of all 102,917 K=30 pairs, GM-741) |
| CE model pin | `l6` sha `c80a8b34…` | `qat` sha `9eb66866…` = `rerank_eval.SHIPPED_CE['qat']['sha']`; `v2/work/models/g-mesh-reranker-l6-qat-quint8/model.onnx` hashes to it (checked) |
| blend beta (decides the shown row, so `cos_t`, `logit_t`, `gap_logit`, `has_doc`, language one-hots and the label) | 20.0 | `SHIPPED_CE['qat']['betas']['jina']` = **5.0** (fitted on FIT in GM-741, = `rerank::QAT.betas.jina`) |

Paths are under `~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-eval-data/v2/work`.

**Nothing has to be rescored.** Dry run in this slice (scratch script, counts
only, no outcome read): `G.setup(work, work/"rerank_cache_gm741_qat", None,
"qat")` then `gm461.features(..., beta=5.0)` loads all 3,431 rows with no cache
miss (`ModelCache.get` raises `KeyError` on a miss), 1,652 NL rows, 807 FIT,
0 confident skips, 0 shown rows outside go/python/rust/typescript, sha matches
the pin. `real 31.42 user 13.30 sys 1.85` at load 160.

## 2. Fit script and the split

Same script, parameterised, no new recipe:
`eval/embedding/gm735_nl_verdict_export.py --work <v2 work> --ce qat`
(`uv run --no-project --python 3.12 --with numpy --with "tokenizers==0.21.*" python …`).

- `--ce {l6,qat}` replaces `CE = "l6"`; the beta pin becomes per CE
  (`{"l6": 20.0, "qat": 5.0}`), still checked against `SHIPPED_CE` so a later
  beta change stops the export; the default cache dir becomes per CE
  (`l6` → `rerank_cache_gm700_rust`, `qat` → `rerank_cache_gm741_qat`).
- Output paths per CE (see 3): `core-mcp/src/nl_verdict_model_<ce>.rs`,
  `core-mcp/src/testdata/nl_verdict_parity_<ce>.json`. `--check` diffs the
  chosen CE's pair. `--ce l6 --check` must report "up to date" against the
  renamed l6 files: this proves the parameterisation did not move the recipe.
- **Split:** unchanged code path. `fit = [r for r in nl if not r["ho"]]`;
  lambda (5-fold CV, seed 461), coefficients, the GM-461 sign stops and the
  per-language matched thresholds (F4 kept count on FIT, midpoint rule) all
  read `fit` only. Held-out rows enter only for features/z/verdict (fixture,
  1e-6 tie margin, feature controls); no held-out label is read. A stop rule
  firing (sign stop, gradient norm, midpoint changing a FIT kept count, tie
  margin) ends the code slice and goes back to the orchestrator; no re-tuning.
- Held-out status: read for qat *ranking* in GM-741 (beta was fitted on FIT)
  and for the l6 verdict in GM-735; no verdict parameter has been chosen on it
  at qat. Same Q1-A rule as GM-735: one read, fixed rule (section 4).

## 3. Code change: which stacks the gate accepts

`stack_fits` reads only the generated `STACK_*` constants; its one production
caller is `search_code::first_page_reranked` (via `Reranker::fitted_stack`).

**Option A, both stacks (recommended).** Two generated model files, the gate
picks the one matching the loaded stack: jina + `l6` @ 20 → the GM-735 constants
unchanged (already measured); jina + `qat` @ 5 → the refit. Any other stack
or an override keeps F4, as today.
Why: g-mesh never downloads on its own, and ADR 0044's fallback loads `l6`
when the default `qat` is not fetched. Every user who upgrades without running
`g-mesh model fetch` ranks with `l6`; with a qat-only gate all of them, plus
anyone who pins `l6` for rollback, silently lose the learned verdict.
Cost: a `Model` struct and a lookup instead of free constants, a second
~2-3 MB fixture, the parity test run per model. The l6 pair is retired with
`l6` itself.

**Option B, qat only.** Regenerate the one model file for qat. Simpler, one
fixture. Rollback consequence: a user on `l6` (not fetched, pinned, or the
release-side rollback `RerankVariant::DEFAULT = L6`) gets F4 for prose, i.e.
GM-735's gain is gone for them; the release-side rollback would also need
the l6 constants regenerated (`--ce l6`) or reverted from git.

This is owner question Q1. The edit map below is for A; B is A minus the
`Model` refactor and the l6 files.

TypeScript: stays in `FLOOR_LANGUAGES` for both models (owner, GM-788: a
separate TS model task). The qat fit still fits a TS threshold so the parity
test covers it, as GM-735 did.

## 4. Edit map, measure command, tests and controls

g-mesh calls behind this map (server indexes the main checkout; the branch
differs only in GM-743's flip, which touches none of these symbols):

- `find_callers stack_fits` → `search_code::first_page_reranked`
  (`core-mcp/src/search_code.rs:497`, call at :523), plus one non-call ref in
  `core-mcp/src/nl_verdict_tests.rs`.
- `find_references STACK_RERANK` / `STACK_CE_SHA256` → `nl_verdict::stack_fits`
  only; `find_references STACK_BETA` → `stack_fits`,
  `nl_verdict_tests::nl_verdict_parity_with_the_export_on_every_prose_row`,
  `nl_verdict_tests::nl_verdict_constants_equal_the_fixture_model_block`.
  (Rust semantic tier was `absent`, so `model::STACK_*` uses inside
  `nl_verdict_constants_name_the_fitted_stack` and the fixture-block test were
  found by grep in that one known file.)
- `MEAN`/`SD`/`WEIGHTS`/`INTERCEPT`/`THRESHOLD_BY_LANGUAGE` are read only in
  `nl_verdict.rs` (`threshold`, `z`) and the tests file.

### Code slice

| file : symbol | change |
|---|---|
| `eval/embedding/gm735_nl_verdict_export.py`: `CE`, `BETA_PIN`, `shipped_beta`, `build`, `render_rs`, `main` | `--ce`, per-CE beta pin, cache dir and output paths (section 2); `render_rs` emits a `pub const MODEL: super::nl_verdict::Model = Model { columns, mean, sd, weights, intercept, threshold_by_language, stack: Stack { embedding, rerank, beta, window, ce_sha256 } }` (keep `repr` floats); header unchanged |
| `core-mcp/src/nl_verdict_model.rs` → `nl_verdict_model_l6.rs` | regenerated with `--ce l6` into the new shape; numbers bit-identical to today's |
| `core-mcp/src/nl_verdict_model_qat.rs` (new) | generated with `--ce qat` |
| `core-mcp/src/testdata/nl_verdict_parity.json` → `nl_verdict_parity_l6.json`; `nl_verdict_parity_qat.json` (new) | written by the export |
| `core-mcp/src/nl_verdict.rs`: `stack_fits` → `fitted_model(embed, rerank, beta, overridden) -> Option<&'static Model>`; `threshold`, `features`, `z`, `refuses`, `shipped_refuses` take `&Model` | same conditions per model (embedding, rerank name, beta bits, `!overridden`, `rerank::WINDOW`, `spec().onnx_sha256`); `MODELS: [&Model; 2]`; `FLOOR_LANGUAGES` unchanged |
| `core-mcp/src/search_code.rs`: `first_page_reranked` (:521-523) | keep the returned `&Model` and pass it to `shipped_refuses` instead of a bool |
| `core-mcp/src/lib.rs` (`mod nl_verdict_model`) | two `mod` lines |
| `eval/embedding/gm735_nl_verdict_measure.py`: `CE`, `shipped_constants`, `main` | `--ce` (default `qat`), reads `nl_verdict_model_<ce>.rs`/fixture `_<ce>`, stack check against `SHIPPED_CE[ce]`, cache dir per CE; criterion 2 on the shipped arm (below) |
| ADR 0048 | stack gate: two fitted stacks (or qat only under B); fix the stale `core/src/mcp/` paths; Consequences: refit per stack |
| ADR 0044 | the GM-743 consequence note: "re-fitted in GM-802" |
| `CHANGELOG`/release notes | one line: the prose verdict now applies on the default qat stack |

### Measure slice (pre-registered before held-out is read)

```
cd eval/embedding
uv run --no-project --python 3.12 --with numpy --with "tokenizers==0.21.*" python \
  gm735_nl_verdict_measure.py --work <v2 work> --ce qat --side fit    --out <fit.json>
# FIT must reproduce the export's kept targets per shown-row language, misled delta 0.0
uv run … gm735_nl_verdict_measure.py --work <v2 work> --ce qat --side heldout --out <ho.json>   # once
```

Rule, unchanged from GM-735 section 4 except what ships: paired bootstrap vs
F4 **at qat beta 5** (what users get on qat without the refit), 10,000
resamples, seed 735.

- The model arm is the **shipped** verdict: a shown TypeScript row keeps F4
  (`FLOOR_LANGUAGES`). The code slice must check how `as_verdict` treats a key
  absent from `zmap` and drop TS-shown keys accordingly.
- Criterion 2: pooled NL dCW over query languages go/python/rust (equal
  weights), one-sided 95% upper bound < 0.
- Criterion 3: per query language go/python/rust, misled delta point estimate
  <= +3 pts; 95% interval reported.
- Reported, not decisive: the GM-735 shape (model on all four languages,
  TS included), and qat-refit vs the l6 verdict from GM-735's results.
- A failing language goes to the owner (agreed plan), no fallback or re-tuning
  by the measure slice.
- Under A also re-run `--ce l6 --side fit` once: it must print GM-735's FIT
  kept counts (go 39, python 46, rust 42, typescript 31) and dCW -17.38.

### Tests (`core-mcp/src/nl_verdict_tests.rs`)

- Parity: run `nl_verdict_parity_with_the_export_on_every_prose_row` and
  `nl_verdict_constants_equal_the_fixture_model_block` for each model against
  its fixture (`blended_order` at that model's `stack.beta`).
- `nl_verdict_constants_name_the_fitted_stack`: l6 model ↔ `rerank::L6`
  (sha, beta bits), qat model ↔ `rerank::QAT`.
- `nl_verdict_stack_gate_passes_only_the_fitted_stack`: jina+qat@5 → qat
  model; jina+l6@20 → l6 model; qat@20, l6@5, cre, an override of an equal beta
  (5.0 on qat, 20.0 on l6) → none.
- `nl_verdict_handle_uses_the_model_only_on_the_fitted_stack`: the default
  reranker helper becomes `RerankVariant::Qat`; overridden arm uses `Some(5.0)`;
  add an l6-at-20 arm that still takes the model (A) / keeps the floor (B).
  `refusing_in`/`keeping_in` (logit -50/+50) assert themselves per model; adjust
  the logits only if a refit model does not separate them.

Controls (6; revert code, never tests):

| control | test that must fail |
|---|---|
| restore the pre-refit single l6 model as the only entry in `MODELS` | qat gate test, handle test (qat arm) |
| swap the two fixtures' file names in the parity test's `FIXTURE` map | both parity tests |
| `fitted_model` drops the beta comparison | gate test (qat@20) |
| `fitted_model` drops `!overridden` | gate test, handle test (override arm) |
| `fitted_model` ignores the embedding | gate test (cre) |
| `Reranker::fitted_stack` reports `L6` for every loaded variant | handle test (qat arm) |

## 5. Cost

- No CE scoring, no index or run rebuild (dry run above: complete qat cache).
- Export `--ce qat` + `--ce l6 --check`: ~30-60 s each at today's load
  (dry run `real 31 s`, `user 13 s` at load 160; CPU-bound).
- Measure: FIT and held-out ~10-30 s each (GM-735: `real 8.8 s`/`5.4 s` at
  load 4).
- Rust: `core-mcp` lib build plus the `nl_verdict_tests` filter; build time
  dominates (minutes at load 100+). Verify: `scripts/test-local.sh --base
  release-4.45.0` plus 6 controls in one throwaway worktree.
- Fixtures: +2-3 MB in git for the qat fixture (A and B both rewrite one).

## 6. Owner question

**Q1. Should users who stay on the old reranker keep the "nothing found"
filter?** After this release, search uses the new reranker (qat) by default,
and the filter is retrained for it. But g-mesh never downloads models on its
own: a user who upgrades and does not run `g-mesh model fetch` keeps searching
with the old reranker (l6), and so does anyone who switches back to it.

- **Keep the filter for both rerankers (Recommended).** The old filter stays
  for l6, the new one is added for qat. Benefit: nobody loses the filter after
  upgrading. On GM-735's measurement that is ~17 pts fewer confident wrong
  answers on prose queries and 22 pts fewer false "found" in Go. Risk: two sets
  of numbers and two test files to maintain until l6 is retired; a little more
  code.
- **Only qat.** Benefit: simpler, one set of numbers. Risk: everyone still on
  l6 (not fetched, or rolled back) quietly goes back to the old simple rule for
  prose queries until they run `model fetch`.

## Owner decisions (2026-12-28)

- Q1: "Для обоих реранкеров (Recommended)" - the verdict keeps the l6 constants for the l6 stack and adds refit constants for the qat stack; the gate accepts both.
