# GM-795: how the QAT reranker does on GDScript (design)

Status: design, for owner review. No code, no queries, no measurement yet.
Base: `release-4.45.0` (57a1b373).

## 0. Summary

**The question.** g-mesh's `search_code` finds code by meaning. It first ranks
symbols by embedding similarity (a vector model, jina), then a small
*reranker* (a cross-encoder: a model that reads the query and one symbol's
text together and scores the pair) reorders the top 30. Two rerankers ship:

- **L6**: `cross-encoder/ms-marco-MiniLM-L6-v2` as published. Today's default.
- **QAT**: the same model fine-tuned on code-search pairs with
  quantization-aware training (GM-734, shipped by GM-741, published by
  GM-756). Opt-in today (`G_MESH_RERANK_MODEL=qat`).

QAT beat L6 on the v2 eval set (Go, Python, Rust, TypeScript): held-out NL
r@10 67.5 to 72.0, MRR 46.3 to 52.8 (`docs/results/gm-741-qat-reranker.md`).
GM-743 will make QAT the default for every language. GDScript (Godot's
language, indexed since GM-755) has never been measured: it has no query set.
This read decides whether GDScript needs an exception.

**The proposal.**

| item | proposal |
|---|---|
| Corpora | lovecraft-td (200 positives) + Pixelorama, MIT (100 positives) |
| Set size | 300 NL positives + 75 absent queries (power calc, section 2) |
| Authoring | GM-460 process, blind, seed 795, three fresh authors |
| Arms | no rerank / L6 at its shipped blend weight 20 / QAT at 5; no new fitting |
| Primary metric | NL MRR, QAT minus L6, paired bootstrap |
| Decision rule | QAT for all unless GDScript shows QAT *significantly* worse (section 5) |
| Harness | one new driver script and four small edits to existing scripts (section 7) |

**One finding before any measurement** (section 6): the reranker's text
builder treats GDScript like a brace language. For 14% of GDScript functions
(338 of 2,369 in lovecraft-td) the body snippet it shows the reranker skips
the first body lines, because a `{` (a dictionary literal) or a `#` comment
containing `{` is taken as the end of the function header. The read measures
the text as shipped; fixing it is a separate task (owner question 4).

## 1. Corpora

### 1.1 What is eligible

A *target* is a symbol an author writes a query for. Eligible targets are
what `eval/embedding/sample_targets.py` keeps: symbols with a doc comment or
a signature, not test code, present at the pinned commit. Counted on the
GM-794 index of lovecraft-td (`.data/g-mesh/GM-794/after/run2/.../index.db`,
2026-12-27), with `addons/` (the third-party gdUnit4 test framework, 236 of
652 files) also removed:

| corpus | functions | types | other (vars, consts, signals, enum values) | of which with a doc comment |
|---|---|---|---|---|
| lovecraft-td | 2,369 | 229 | 2,508 | fn 1,653 / type 38 / other 1,239 |

The sampler draws 6 functions : 3 types : 1 other per 10 targets and hands
a slot to functions when a stratum runs out. lovecraft-td has 229 types, so
260 targets (200 positives x 1.3 for skips) take about 78 types: enough.
Targets are not the constraint; authoring cost and representativeness are.

### 1.2 The corpora

| corpus | language | source | pin | licence | positives / absent |
|---|---|---|---|---|---|
| lovecraft-td | gdscript | `~/Projects/ClaudeProjects/lovecraft-td` (GitHub `madmurdok/-lovecraft-td`, public) | `5d3c6cd17947372bc40c50083c5cde7fa92cb953` (HEAD 2026-12-27; the harness slice re-pins to the HEAD of that day and records it) | owner's own project, no LICENSE file | 200 / 50 |
| pixelorama | gdscript | `https://github.com/Orama-Interactive/Pixelorama.git` | `f335ce33ea7c1cf322b796b5f6282408cff25399` (master, 2026-12-27) | MIT | 100 / 25 |
| (reserve) godot-open-rpg | gdscript | `https://github.com/gdquest-demos/godot-open-rpg.git` | `d59f2f71bc046ac53239a4e590861269e7100a36` | MIT | not used unless Pixelorama fails to index |

Pixelorama is a pixel-art editor in Godot 4 (`config_version=5`, features
"4.8"), 250 `.gd` files of which 39 under `addons/`. Licences and pins read
with `gh api` on 2026-12-27.

**Why a second corpus.** The decision covers every Godot user, not only
lovecraft-td. lovecraft-td is one project by one author, written largely by
agents, and 70% of its functions carry a `##` doc comment; public Godot code
is usually much less documented, and doc comments are a large part of what
both the embedder and the reranker read. A third of the set from Pixelorama
tests the result on a different style at little extra cost. Risk: the
GDScript plugin was built and checked against lovecraft-td only; Pixelorama
may hit parser gaps. The harness slice indexes it first and reports the
indexed-file count; if fewer than 90% of its non-addon `.gd` files index,
godot-open-rpg (78 non-addon files) replaces it.

## 2. Set size (power calculation)

**What is estimated.** Per query, the reciprocal rank (RR: 1 for the right
answer at position 1, 1/2 at 2, ...) under QAT minus under L6. The mean of
that difference is the MRR delta. The decision (section 5) asks whether QAT
is no more than a margin worse than L6 on GDScript.

**Formula** (non-inferiority, paired, normal approximation as in
`gm460_sizing.py` and `int8_confirm_power.py`):
`n = ((z_(1-alpha) + z_(1-beta)) * sd / (true delta + margin))^2`.

**Inputs.**

| input | value | where from |
|---|---|---|
| alpha | 0.025 one-sided (the lower end of a two-sided 95% CI) | GM-741 section 6 convention |
| power | 0.80 | GM-422 convention |
| margin | 5 MRR points | owner question 2; QAT's gain on v2 was +6.5 pts, so a GDScript loss inside 5 pts is smaller than the gain elsewhere |
| true delta assumed | 0 (QAT gains nothing on GDScript) | conservative: if GDScript gains like the other languages, power is higher |
| sd of the per-query RR difference | 0.30 planned (range 0.25-0.35) | see below |

**Where the sd comes from.** Stored per-query results of GM-761
(`.data/g-mesh/g-mesh-data/gm761/measure-r3g/test/pq_*.jsonl`, NL held-out,
681 queries) give how often the top answer flips between two arms: L6 to
QAT on the CRE embedder 10.7% of queries (50 better, 23 worse); no rerank to
L6 on jina 18.1%. A flip moves RR by at least 0.5, so the RR difference's sd
sits around 0.25-0.35. The stored files hold rank-1 only, not RR, so 0.30 is
a planning value. The harness slice measures it exactly before authoring
(control V1 in section 7 also prints the sd of jina L6@20 vs QAT@5 on v2);
if it exceeds 0.35, n is recomputed with the same formula, rounded up to 25,
and the owner is told before authoring starts.

**Result.**

| sd | margin 5, true 0 | margin 4, true 0 | margin 3, true +3 | 95% half-width at n = 300 |
|---|---|---|---|---|
| 0.25 | 197 | 307 | 137 | 2.8 pts |
| 0.30 | **283** | 442 | 197 | 3.4 pts |
| 0.35 | 385 | 601 | 268 | 4.0 pts |

**Proposed: 300 NL positives** (283 rounded up), split 200 lovecraft-td /
100 Pixelorama, plus **75 absent queries** (a quarter of the positives, the
GM-460 ratio; 50 / 25). 300 also detects a true 5-point *loss* (two-sided
0.05) with 80% power. The absent queries do not size the decision: they
carry the control in section 5 and the confident-wrong rate on absent pages.

**No FIT/held-out split.** v2 splits every set in two by the hash of the
query id (D6 of `docs/architecture/embedding-eval.md`): one half fits
constants (blend weight, floors), the other judges. This read fits nothing
(section 4), so every GDScript query is a test query and the full 300 count.
The id-parity halves stay defined, so a later GDScript fit (if ever) must be
judged on the odd half only.

## 3. Query authoring

The GM-460 process (`docs/design/GM-460-enlarged-nl-eval.md` section 5, on
top of D3 of `docs/architecture/embedding-eval.md`), with these values:

1. **Eval dir** `eval/embedding/gd/` (pattern of `v2/`): `corpora.toml`
   (section 1.2), `variants.toml` a symlink to `../variants.toml`,
   `targets/<corpus>.jsonl` + `.skips.jsonl`, `queries/<corpus>.jsonl`, no
   mechanical name queries, `work/` gitignored.
2. **Snapshots.** Each corpus is indexed by a release build of the GM-795
   base with the GDScript plugin installed (`g-mesh plugins install gdscript
   --from <worktree build>`), then `debug-embed-eval snapshot`. The snapshot
   sha256 is recorded before sampling; a different sha stops authoring.
3. **Targets.** `sample_targets.py --language gdscript --seed 795
   --exclude-path addons/` (new flag, section 7), count 260 (lovecraft-td)
   and 130 (pixelorama). No `--exclude` of earlier studies: they share no
   corpus with this one.
4. **Ids fixed before any text:** positives `ltd-g001..ltd-g200` and
   `pxo-g001..pxo-g100` in target order, shapes alternating phrase /
   sentence starting with phrase; absent continue the numbering
   (`ltd-g201..ltd-g250`, `pxo-g101..pxo-g125`).
5. **Authors:** three fresh agents, each with only the brief below:
   A = lovecraft-td targets #1-#130 (ids g001-g100, absent g201-g225),
   B = lovecraft-td targets #131-#260 (ids g101-g200, absent g226-g250),
   C = pixelorama (all). Splitting lovecraft-td keeps each author's context
   within one sitting. A and B both read the whole corpus for expected sets,
   and the verify slice checks their expected sets for collisions.
6. **Checks before freeze:** `check_queries.py <corpus> --checkout ...
   --eval-dir eval/embedding/gd --seed 795`; the harness's resolve step
   (`debug-embed-eval run` fails on an expected symbol that does not resolve
   or has no embeddable text); `v2/neardup.py`-style review within the set
   (token Jaccard >= 0.5 read by hand).
7. **Freeze:** one commit adds `gd/queries/*`, `gd/targets/*` and
   `docs/results/gm-795-gdscript-eval.md` (each file's sha256 and counts),
   before any arm runs.

### 3.1 Authoring brief (given verbatim to each author)

> You write natural-language search queries for an evaluation of g-mesh's
> code search on GDScript (Godot 4). Corpus: `<corpus>` checked out at
> `<checkout>` (commit `<pin>`). Your targets: rows `#<from>`-`#<to>` of
> `eval/embedding/gd/targets/<corpus>.jsonl`. Your ids:
> `<prefix>-g<NNN>` from `<first>` to `<last>` in target order; absent ids
> `<prefix>-g<a1>`-`<prefix>-g<a2>`. Shapes alternate: odd ids a phrase of
> 3-7 words, even ids a sentence of 10-25 words.
>
> For each target, in order:
> 1. Read the target's code at the pin (file and line are in the target
>    row). Read enough around it to know what it does and what calls it.
> 2. Write the query a developer would type when they want this behaviour
>    and do not know the symbol's name: describe what it does, not what it
>    is called. Do not copy identifiers; at least half of your positives
>    must share no word of 4+ letters with the expected symbol's name
>    (camelCase and snake_case split).
> 3. The expected set is every symbol that answers the query equally well
>    (a method and the one-line wrapper that only forwards to it, two
>    overrides doing the same thing). Find them by reading, `grep`, and the
>    structural g-mesh tools (`find_references`, `find_callers`,
>    `find_implementations`, `get_file_outline`). Keep it to 1-3 symbols; if
>    more qualify, rewrite the query to be specific. Give `filePath` (from
>    the project root), `qualifiedName` exactly as the target row spells it
>    (a script with `class_name X` is `X`, its method `X.method`; a script
>    without `class_name` is `res://path/file.gd`), and `kind`.
> 4. You may skip a target only when no honest behaviour query exists (an
>    empty stub, a bare constant with no meaning beyond its value, a getter
>    that only returns a field): write `{"n", "qualifiedName", "reason"}` to
>    `targets/<corpus>.skips.jsonl` and take the next target. Do not skip
>    because a query is hard to write.
> 5. Absent queries: behaviour a Godot project of this kind could plausibly
>    have but this one does not (for a tower-defence game, e.g. "save the
>    game state to the cloud"). Prove absence with `grep` over the whole
>    checkout (including `addons/`) and structural lookups; record the
>    proof in `derivation`. Expected set empty.
> 6. One JSON object per line in `queries/<corpus>.jsonl`, fields `id`,
>    `corpus`, `language` (`"gdscript"`), `kind` (`positive`/`absent`),
>    `shape`, `text`, `expected`, `derivation` ("Target sampled (seed 795,
>    #N). Read <file>:<lines>: <what it does>. Also acceptable: ... Not ...:
>    ..."), `author` (`gm795-blind-<letter>`).
>
> You must not: call `search_code`, the semantic fallback of
> `find_definition` (a name lookup that returns "closest by meaning"
> candidates: discard those), or any embedding or reranking model; open
> `docs/results/`, any `work/` directory, any `rankings.jsonl`, or
> `docs/design/GM-795-*`; ask which queries are scored or how. Structural
> g-mesh tools, `grep` and file reading are allowed.

## 4. Arms and blend weights

The product orders a reranked window by `logit + beta * cosine` (the
reranker's score plus the embedding similarity weighted by *beta*, the blend
weight). Each reranker has its own beta per embedder, fitted once on v2 FIT:

| arm | reranker | beta over jina cosines | source |
|---|---|---|---|
| OFF | none (`G_MESH_RERANK=off`): embedding order | - | |
| L6 | today's default | **20.0** | `core-embed/src/rerank.rs:117` `L6.betas.jina` (Rust-fitted, GM-759) |
| QAT | GM-743's candidate | **5.0** | `core-embed/src/rerank.rs:104` `QAT.betas.jina` (GM-741 FIT) |

Embedder: jina int8 on the structured text (`jina-v2-base-code-int8-structured`,
the product default, `EmbedVariant::DEFAULT = Jina`). Window K = 30, the
product's exact-name skip rule on (`rerank::confident`).

**The shipped betas apply; no GDScript fit.** In the product, beta depends
on the reranker and the embedder, never on the language (`Betas { jina, cre }`,
`rerank.rs:76-90`). A GDScript-only beta would need code that does not exist
and would halve the test set. The read measures what a GDScript user gets.
Reported, not gated: each reranker's best beta on the GDScript set over the
GM-741 grid (0, 1, 2.5, 5, 10, 20, 40, 80, 160, 320), labelled in-sample. If
QAT's best GDScript beta is far from 5 (say 40 or more), that says its
scores are on a different scale for GDScript text, which is worth a task
even when the rule passes.

Note: GM-741 judged QAT against L6 at beta 40; L6's shipped jina beta has
been 20 since GM-759. This read uses 20, the value users run today. The
driver reads both betas from `rerank.rs` rather than copying them
(`rerank_eval.SHIPPED_CE["qat"]["betas"]["jina"]` still says `None`).

**The "no match" warning does not differ between arms for GDScript.** The
page-level warning (`similarity::verdict`) has two parts: a learned verdict
(GM-735, `core-mcp/src/nl_verdict.rs`) valid only on the stack jina + L6 +
beta 20, and per language; and a cosine floor. GDScript has no threshold in
the learned model (`nl_verdict_model.rs:53`, four languages), so it always
falls to the floor, and GDScript's floor is the default 0.53
(`similarity.rs:291` `DEFAULT_FLOOR`, `Floors::of` -> `default`). The floor
reads the cosine of the embedding-order top row, which no reranker changes.
So the warning is identical in all three arms; this is the control in
section 5.

## 5. Metrics and the decision rule

Per query, from the shown order (the reranked window, then the embedding
tail, as `gm461_learned_verdict.quality` scores it):

- **r@10**: an expected symbol is in the top 10.
- **MRR**: mean of 1 / rank of the first expected symbol (0 if absent from
  the list).
- **CW positives** (confident wrong): a wrong top row shown with no warning.
- **CW absent**: an absent query's page shown with no warning.
- **misled**: a warning on a page whose top row is right.

Paired bootstrap: `gm452_paired_bootstrap.run` (the resampling core of
`eval/embedding/gm452_paired_bootstrap.py`), resampling query ids with
replacement, the same ids for both arms, stratified by corpus, seed 795,
10,000 resamples, percentile 95% CI. Delta = QAT minus L6 in points.

**Pre-stated rule for GM-743** (all on GDScript NL, all 300 positives / 75
absent):

| id | metric | rule |
|---|---|---|
| R1 | MRR delta | lower 95% bound >= -5.0 |
| R2 | r@10 delta | point >= -3.0 |
| R3 | CW positives delta | point <= +3.0 (GM-741's per-language bound) |
| C1 | CW absent delta, and the warning of every query | exactly 0 between all three arms (else a harness defect: stop, no verdict) |
| C2 | queries whose top row differs, L6 vs QAT | > 0 (else the A/B measured nothing) |

- **NO EXCEPTION (QAT default for all, GM-743 as planned)** iff R1, R2, R3
  pass.
- **GDSCRIPT EXCEPTION** iff a rule fails *and* the MRR delta's point is
  below 0, and in any case if the MRR delta's upper bound is below 0
  (QAT significantly worse).
- **INCONCLUSIVE** otherwise (a rule fails while QAT's MRR is not below
  L6's): QAT stays the default for all, the result is logged on GM-743, and
  the owner decides whether to enlarge the set.

Reported, not gated: per-corpus deltas (lovecraft-td vs Pixelorama, with
CIs), misled delta, OFF vs L6 and OFF vs QAT, the in-sample best betas,
the share of queries whose expected symbol's CE body was cut by the header
quirk (section 6) and the delta on that subset.

**Why misled is not gated.** The warning is identical in all arms (C1). So
misled can only rise when a warned query's top row turns right, which is a
ranking improvement. Gating it would punish QAT for being better.

**What an exception means in code.** Today the reranker is chosen once per
process (`settings::select_variant`), not per language. An EXCEPTION
verdict means GM-743 either adds a per-language choice (L6 for rows in
GDScript windows: windows can mix languages, so this is a real design
question) or ships QAT for all with a known GDScript regression. That
choice goes to the owner with the numbers; this read does not make it.

## 6. The cross-encoder text and the harness

### 6.1 CE text for GDScript nodes

The reranker reads, per symbol, `E\nP\nbase\nB` (`core-embed/src/ce_text.rs`,
ADR 0042): E = the words of its kind and enclosing class, P = the words of
its file path, base = doc comment + signature, B = up to 48 tokens of body
lines after the signature. It is built in one place, `ce_text::ce_text`,
called only by `search_code::window_texts`, called only by
`search_code::first_page_reranked` (appendix). Nothing branches on GDScript;
two functions branch on Python only:

- `signature_end` finds the last header line: for Python the first line
  ending in `:` at bracket depth 0; for every other language the first line
  holding `{`, `;` or `=>` at depth 0, with `//` comments and `"`/`` ` ``
  strings skipped.
- `body_lines` skips a leading Python docstring.

GDScript (`func f(x: int) -> void:`) is Python-shaped but takes the brace
branch. For most functions no `{`/`;` occurs at depth 0, `signature_end`
returns the start line, and the body begins on the next line: correct by
accident. It goes wrong when a body line holds `{` (a dictionary literal
`var roots := {}`) or `;`, or a `#` comment holds one (`#` is not a comment
in the brace branch): the body then starts after that line. Counted with the
Python port (`gm462_ce_text.py`, identical to the Rust by ADR 0042) on
lovecraft-td's eligible nodes:

| kind | nodes | header end differs from the Python rule | body empty under the shipped rule |
|---|---|---|---|
| Function | 2,369 | 338 (14%) | 6 |
| Type (script classes) | 229 | 199 (87%) | 2 |

For a script class (a whole file) neither rule is meaningful: the brace rule
starts the body after the first `{` anywhere in the file, the Python rule
after the first `func` line.

Decision for this read: **measure the text as shipped** (that is what users
get, and Rust and Python agree on it, so the offline scores equal the
product's). The driver reports the affected share and the deltas on that
subset. A fix (route `gdscript` through the Python branch, re-pin
`core-embed/src/testdata/ce_text.json` from `gm698_ce_text_fixture.py`) is
owner question 4; if wanted, it is measured as a context arm by building the
pair texts with the fixed rule for both rerankers (two extra Rust scoring
dumps, about 5 minutes each at GM-741's rate), not by changing the product first.

`gm698_ce_text_fixture.py` had no GDScript case when this note was
written. The fix shipped in 4.45 (GM-799): GDScript takes the Python header
rule, a script class's header is its column-0 `class_name`/`extends` lines,
and the fixture gained GDScript cases. The decision above was superseded by
9.1 items 4-5: the verdict is read on the product's (fixed) text, and the
pre-4.45 text is a context arm (`--header-rule shipped`).

### 6.2 Do the eval scripts accept gdscript?

| script | gdscript today | needed |
|---|---|---|
| `core/src/cli/embed_eval.rs` (`debug-embed-eval snapshot/run`) | yes: copies a daemon's index, language-agnostic; `GATED_FLOOR_LANGUAGES` concerns D6 floor fitting, not used here | nothing |
| `sample_targets.py` | yes (`--language` filters `nodes.language`) | `--exclude-path` for `addons/` |
| `check_queries.py` | no: `PREFIX`/`LANGUAGE` maps (`:30-47`) lack the corpora | two entries each |
| `rerank_eval.py` `Corpus` | yes, but needs runs of `jina-v2-base-code-fp32`, `gte-small`, `jina-v2-base-code-int8` besides the structured arm (manifest consistency) | run all four arms (no edit); `LANGS` (`:63`) is not used by the new driver |
| `gm462_ce_text.py` / `gm462_ce_enriched.build_texts` | yes (language-agnostic, see 6.1) | nothing |
| `gm700_rust_pairs.py` `setup` | hard-codes `eval_dir = HERE / "v2"` (`:46`) | `--eval-dir`, default v2 |
| `gm701_floor_or_blend.setup` | hard-codes v2 (`:49`) | `eval_dir` parameter, default v2 |
| `gm461_learned_verdict.py` | v2-bound: STOP controls reproduce v2 counts; learned-verdict fit irrelevant here | not used; the driver reuses `arm_outs`, `quality`, `per_query_rows` |
| `gm452_paired_bootstrap.py` | stack mode drops rows outside `LANGS` (`paired`, `:113-122`) | `--langs`, default the four |
| `rerank_eval.shipped_floors` | broken for every language: parses `"go" => 0.57` arms that `similarity::floor` no longer has (returns `{}`) | not used; the driver parses `DEFAULT_FLOOR` itself. Pre-existing; noted only |
| `.gitignore` | `/eval/embedding/v2/work/` only | add `/eval/embedding/gd/work/` |

## 7. Edit map for the harness slice

| # | file | function / lines | change |
|---|---|---|---|
| E1 | `eval/embedding/sample_targets.py` | `main`, args `:116-130`, frame loop `:156-172` | `--exclude-path PREFIX` (repeatable): drop rows whose `filePath` starts with it, counted in `dropped["excluded_path"]`, recorded in `meta`. No flag: output byte-identical |
| E2 | `eval/embedding/check_queries.py` | `PREFIX`, `LANGUAGE` `:30-47` | `"lovecraft-td": "ltd"`, `"pixelorama": "pxo"`; both `"gdscript"`. Confirm the id regex accepts `-gNNN` |
| E3 | `eval/embedding/gm701_floor_or_blend.py` | `setup` `:44-58` | parameter `eval_dir=HERE / "v2"` replacing the literal |
| E4 | `eval/embedding/gm700_rust_pairs.py` | `setup` `:44-52`, `main` | `--eval-dir` (default `HERE / "v2"`) passed to the namespace |
| E5 | `eval/embedding/gm452_paired_bootstrap.py` | module `LANGS` `:47`, `paired` `:113-122`, `main` `:150+` | `--langs` (comma list, default the four) used by `paired` and the per-language table |
| E6 | `eval/embedding/gm795_gdscript_read.py` (new) | whole | the driver, below |
| E7 | `eval/embedding/gd/` (new) | `corpora.toml`, `variants.toml` symlink, `README.md` | section 3 step 1 |
| E8 | `.gitignore` | `:20-22` | `/eval/embedding/gd/work/` |
| E9 | `eval/embedding/test_gm795_read.py` (new) | | tests of E1, E5, E6 (controls below) |

**E6, the driver.** `gm795_gdscript_read.py --work W --eval-dir
eval/embedding/gd --l6-cache C1 --qat-cache C2 --out DIR`:

1. `gm701.setup(work, cache, ce=..., eval_dir=...)` once per reranker: the
   K=30 windows of the structured jina run, ship texts, Rust-scored logits.
2. Betas parsed from `core-embed/src/rerank.rs` (`QAT`/`L6` `betas.jina`);
   floor parsed from `core-mcp/src/similarity.rs` (`DEFAULT_FLOOR`); STOP if
   `core-mcp/src/nl_verdict_model.rs` `THRESHOLD_BY_LANGUAGE` names
   `gdscript` (the learned verdict would then apply and C1's premise fails).
3. Arms OFF / L6 / QAT via `gm461.arm_outs` at each beta; every authored
   query marked as test (`held_out = True`; logged as a deviation from the
   id-parity split, section 2).
4. Per-query JSONL in `gm461.per_query_rows` format plus `rr`, `hit10`,
   `corpus`, `body_cut` (expected symbol's CE body differs from the Python
   rule); bootstrap via `gm452.run` with corpus strata, vectors
   `(rr,1, hit10,1, cw_pos,den)` and `(misled,den, cw_abs,den, ...)`.
5. The section 5 table and verdict to `DIR/verdict.md` and `.json`.
6. `--v2-control`: the same code on the v2 work dir with L6 at beta 40 and
   QAT at 5 must reproduce GM-741's held-out NL r@10 / MRR (67.50 / 46.33
   and 71.99 / 52.79) to two decimals; then prints the sd of the per-query
   RR difference at the shipped betas (20 vs 5) for the sizing check.

**Order of the later slices.** harness (E1-E9, V1 run) -> owner sees V1's
sd if > 0.35 -> index + snapshot + sample -> three authors -> checks and
freeze commit -> embed four arms per corpus (`debug-embed-eval run`) ->
Rust dumps for L6 and QAT (`gm700_rust_pairs.py dump/import --eval-dir gd`
+ `dump_logits_for_the_offline_eval`) -> driver -> verdict.

### 7.1 What the verify slice controls

Revert-controls (each reverts the code, never the test; the test must fail;
tests in `eval/embedding/test_gm795_read.py`). Ten, not eight: the merge of
GM-799 added two behaviours (kind reaches the header rule, `body_cut` against
the pre-4.45 rule).

1. E1: drop the `--exclude-path` filter in `sample_targets.py` ->
   `ExcludePath.test_prefix_drops_rows_and_is_recorded`.
2. E3/E4: put the v2 literal back in `gm701_floor_or_blend.setup` ->
   `EvalDirParameters.test_gm701_eval_dir_and_rule_are_honoured`.
3. E5: make `gm452_paired_bootstrap.paired` loop over `LANGS` (ignore
   `--langs`) -> `Langs.test_gdscript_rows_kept_with_langs`.
4. Header rule: make `header_rule("shipped")` a no-op in `gm462_ce_text.py`
   (`_pre_fix` stays False) -> `HeaderRule.test_shipped_reads_gdscript_with_the_brace_rule`
   and `test_script_class_header_only_in_the_product_rule`.
5. E6 betas: swap the QAT/L6 parse -> `RustConstants.test_beta_parse_does_not_swap_qat_and_l6`.
6. E6 guard: search the whole source instead of the threshold table ->
   `Guard.test_doc_comment_naming_gdscript_does_not_stop`.
7. Driver: disable the STOP in `arm_rows` on a query with no row ->
   `ArmRows.test_a_query_without_a_row_stops`.
8. Driver: `read` ignores `--decide-on` -> `Read.test_decide_on_python_uses_the_fixed_pair`.
9. Port: `body` calls `body_lines` without the kind ->
   `HeaderRule.test_kind_reaches_the_header_rule`.
10. Driver: `body_cut` builds its reference body outside
    `header_rule("shipped")` -> `BodyCut.test_marks_queries_whose_expected_body_differs_between_the_rules`.

End-to-end controls (no revert):

- **V1** `--v2-control` reproduces GM-741's four numbers exactly.
- Old commands unchanged: `v2/sample.sh` re-sample byte-identical;
  `gm452_paired_bootstrap.py` on GM-741's stored stack files gives the same
  JSON without `--langs`.
- At measurement: C1 and C2 of section 5; OFF arm's order equals the
  embedding order on every query; the snapshot sha matches the frozen record.

## 8. Risks

- **One game plus one app.** Two projects cannot speak for all Godot code.
  The per-corpus split is reported so a disagreement between them is
  visible.
- **Agent-written lovecraft-td.** Its high doc-comment density may flatter
  both rerankers equally; the paired design cancels most of it, Pixelorama
  checks the rest.
- **The header quirk (6.1)** may hold QAT back on GDScript more than L6 (or
  the reverse). The `body_cut` subset delta shows whether it matters.
- **Cost.** Three authoring agents (the largest share), four embedding arms
  on two ~10-20k-node indexes, two Rust scoring dumps (GM-741's dump of
  103k pairs took 46 min; this set is about 11k pairs per reranker).

## 9. Owner questions

1. **Corpora.** lovecraft-td 200 + Pixelorama 100 (recommended: tests a
   second, less documented style; risk: the plugin may stumble on
   Pixelorama) or lovecraft-td 300 (simpler; risk: the verdict speaks for
   one project).
2. **Margin.** 5 MRR points with 300 positives (recommended: about the size
   of QAT's gain elsewhere; risk: a 3-4 point GDScript loss would pass) or
   4 points with about 450 positives (half again the authoring).
3. **Publishing lovecraft-td queries.** The query files quote lovecraft-td
   file paths and symbol names and go into the public g-mesh repo, as
   task-tracker-mcp's did. lovecraft-td is public on GitHub but has no
   LICENSE file. Commit them (recommended: reproducible like every other
   set) or keep them under `.data/g-mesh/GM-795/` (private; risk: the
   result cannot be re-checked from the repo).
4. **The header quirk.** Measure as shipped and report the affected subset
   (recommended: answers GM-743's question about the product as it is), or
   also add a context arm with the Python-style header rule (two extra
   dumps; tells whether a fix would change the verdict).

### 9.1 Owner decisions (2026-12-27)

1. Corpora: "lovecraft-td + Pixelorama (Recommended)" - section 1.2 as proposed.
2. Margin: "5 пунктов, 300 запросов (Recommended)" - section 2 as proposed.
3. Publishing: "Приватно, в .data/g-mesh". The lovecraft-td targets, queries and
   snapshot record live in `~/Projects/ClaudeProjects/.data/g-mesh/GM-795/gd/`
   and are never committed. The run's eval dir is that private directory; it
   holds both corpora (Pixelorama's files copied in from the repo). The repo's
   `eval/embedding/gd/` holds only the Pixelorama corpus. The freeze record
   (section 3 step 7) lists the sha256 of every file, private ones included,
   in `docs/results/gm-795-gdscript-eval.md`, without their content.
4. Header quirk: "Плюс вариант с исправлением". Two context arms are added:
   L6-fixed and QAT-fixed, the same rerankers and betas with GDScript pair
   texts built by the Python header rule (`signature_end` Python branch,
   docstring skip off). They are reported next to the shipped arms with the
   same bootstrap, and do not change the decision rule of section 5, which
   stays on the shipped text. The driver (E6) gains `--header-rule
   {shipped,python}` for building pair texts; the Rust scoring dumps run once
   per reranker per rule (four dumps). The product fix itself is a separate
   task.
5. Decision arms: "Решать по варианту с исправлением (Recommended)". The
   header fix ships in the same release (GM-799), so the section 5 rule
   (R1-R3, C1-C2, verdicts) is evaluated on the fixed-header arms (L6-fixed
   vs QAT-fixed); the shipped-rule arms are reported beside them as context.
   Before the measurement, the driver's `--header-rule python` must match
   the rule GM-799 ships (script classes included); a mismatch is fixed in
   the driver first.
   Done after GM-799 merged: the port `gm462_ce_text.py` is GM-799's, so
   with no rule set (and under `--header-rule python`) it builds exactly the
   product's text (`core-embed/src/testdata/ce_text.json` pins it). The rule
   names stay: `python` = the product's rule from 4.45 (L6-fixed,
   QAT-fixed; the default of the driver, `gm700_rust_pairs.py` and
   `gm701_floor_or_blend.setup`), `shipped` = the GDScript rule as shipped
   before 4.45 (brace branch of `signature_end`, no script-class rule; arms
   L6, QAT, context). Every text builder passes the node's kind, so a
   script class gets its `class_name`/`extends` header. The `body_cut`
   column marks queries whose expected symbol's body differs between the
   two rules.

## Appendix: cross-file answers and the g-mesh calls behind them

g-mesh had no `select_project` tool in this session; it served the main
checkout's index. The GM-795 branch has no code changes from
`release-4.45.0`, so that index answers for this code.

| question | answer | call |
|---|---|---|
| Where the CE text is built | `ce_text::ce_text` (`core-embed/src/ce_text.rs:54`) | `search_code("build cross-encoder passage text for a node in rerank")` -> file; `get_file_outline(core-embed/src/ce_text.rs, full)` |
| Who calls it | `search_code::window_texts` (`core-mcp/src/search_code.rs:558`) and a test fixture | `find_callers(ce_text::ce_text)`: 2 rows, `allUnresolved: false` |
| Who calls `window_texts` | only `search_code::first_page_reranked` (`:498`) | `find_callers(search_code::window_texts)` |
| Does it branch by language | only Python vs the rest, in `signature_end` and `body_lines` | outline above, then reading those two functions |
| Where the rerank betas live | `VariantSpec.betas: Betas { jina, cre }`, `QAT` (`rerank.rs:94-105`, jina 5.0, cre `CRE_QAT_BETA` 10.0) and `L6` (`:107-118`, jina 20.0, cre `CRE_L6_BETA` 80.0); the CRE values in `core-embed/src/variant.rs:147-150` | `find_definition(BETA)` (only eval scripts: the core constant was renamed), then `grep beta` in `core-embed`/`core-mcp` |
| Who reads them | `RerankVariant::beta` (`rerank.rs:171`); its one call is a method call through `variant` inside `Reranker`'s model loading (`rerank.rs:893`), plus `fitted_for` and tests; the learned verdict pins its own copy `STACK_BETA = 20.0` (`core-mcp/src/nl_verdict_model.rs:61`) | `find_callers(RerankVariant::beta)`: 0 resolved rows, `untypedReceiverCalls` 1 in `rerank.rs` (a call through an un-inferred receiver), confirmed at line 893 by grep |
| Which code chooses L6 vs QAT | `RerankVariant::DEFAULT = L6` (`rerank.rs:121`), read by `settings::select_variant` (`core-embed/src/settings.rs:197`, env `G_MESH_RERANK_MODEL`, then `[rerank] model`, then the default), `rerank::env_rerank_variant`, `Reranker::new`, `Reranker::off`; `select_variant` is called only by `settings::rerank_settings_for`. GM-743 changes `DEFAULT` and must decide `nl_verdict_model::STACK_RERANK = "l6"` (the learned verdict switches off on any other stack) | `find_references(RerankVariant::DEFAULT)`: 4 rows; `find_callers(settings::select_variant)`: 1 row |
| Who reads the similarity floor | `similarity::below_floor`, `find_definition::by_semantic_neighbours`, `shipped_similarity_floor` | `find_callers(similarity::floor)` |
